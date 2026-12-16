//! What the tentacles of Sonarr, Radarr and Prowlarr share.
//!
//! The three apps grew from one code base. They take the same credential, wrap a paged list in
//! the same envelope and write some records in one shape. This module holds only that: each app's
//! own records, its paths and its typed operations stay in its tentacle, and nothing here knows a
//! series from a movie.
//!
//! The module is private. A tentacle re-exports the records it uses, so a caller names them
//! through the app it talks to: `sonarr::QueueStatus`, `radarr::QueueStatus`.

mod models;
pub(crate) mod write;

use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::cache::Cache;
use crate::contract::{Drift, VersionRange};
use crate::http::{Client, Credential, Error, Request, Secret, Settings};
use crate::paging::{self, Page, Paged, Walk};

pub use models::{
	Command, CommandResult, CommandStatus, CommandTrigger, DownloadProtocol, MediaInfo, Quality,
	QualityModel, QualityProfile, QualityProfileItem, QueueStatus, RootFolder, StatusMessage,
	SystemStatus, Tag, TrackedDownloadState, TrackedDownloadStatus,
};

pub use write::{
	QUEUE_ROW, RELEASE, Release, Removal, SEASON, operation, queue_row_target, release_target,
	season_target,
};

use models::PageEnvelope;

/// The header the apps read their API key from.
const API_KEY_HEADER: &str = "X-Api-Key";

/// The connection settings of an app at `base_url` that takes `api_key`.
pub(crate) fn settings(base_url: &str, api_key: Secret) -> Result<Settings, Error> {
	Settings::new(
		base_url,
		Credential::Header {
			name: API_KEY_HEADER,
			value: api_key,
		},
	)
}

/// What differs between the app that reported `status` at `version` and the one a tentacle was
/// written for.
///
/// The apps answer `system/status` on paths that differ only in the API's version, and Sonarr and
/// Radarr share even that. So the name is compared too: a tentacle pointed at the wrong app would
/// otherwise pass.
pub(crate) fn drift(
	versions: VersionRange,
	app_name: &str,
	version: &str,
	status: SystemStatus,
) -> Vec<Drift> {
	let mut drifts: Vec<Drift> = versions.drift("version", version).into_iter().collect();

	if let Some(name) = status.app_name.filter(|name| name != app_name) {
		drifts.push(Drift {
			what: "app name".to_owned(),
			expected: app_name.to_owned(),
			found: name,
		});
	}

	drifts
}

/// A cache of a list an app returns whole.
pub(crate) fn list<T>(client: &Client, ttl: Duration, path: &'static str) -> Cache<(), Arc<Vec<T>>>
where
	T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&(), deadline| {
		let client = client.clone();

		Box::pin(async move {
			client
				.json(Request::get(path), deadline)
				.await
				.map(Arc::new)
		})
	})
}

/// A cache of a list an app returns per parent record, such as the episodes of a series. The key
/// is the parent's id, sent as the query parameter `parent`.
pub(crate) fn list_of<T>(
	client: &Client,
	ttl: Duration,
	path: &'static str,
	parent: &'static str,
) -> Cache<i64, Arc<Vec<T>>>
where
	T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&id, deadline| {
		let client = client.clone();

		Box::pin(async move {
			let request = Request::get(path).query(parent, id);

			client.json(request, deadline).await.map(Arc::new)
		})
	})
}

/// A cache of a list an app returns in pages. `query` is sent with every page and `id` names a
/// record.
pub(crate) fn paged<T>(
	client: &Client,
	ttl: Duration,
	walk: Walk,
	path: &'static str,
	query: &'static [(&'static str, &'static str)],
	id: fn(&T) -> i64,
) -> Cache<(), Arc<Paged<T>>>
where
	T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&(), deadline| {
		let client = client.clone();

		Box::pin(async move {
			walked(&client, walk, path, query, id, deadline)
				.await
				.map(Arc::new)
		})
	})
}

/// A list an app returns in pages, read now, past any cache. `query` is sent with every page and
/// `id` names a record.
pub(crate) async fn walked<T>(
	client: &Client,
	walk: Walk,
	path: &'static str,
	query: &'static [(&'static str, &'static str)],
	id: fn(&T) -> i64,
	deadline: crate::Instant,
) -> Result<Paged<T>, Error>
where
	T: DeserializeOwned,
{
	let fetch = |page: u32, page_size: u32| {
		let mut request = Request::get(path)
			.query("page", page)
			.query("pageSize", page_size);

		for (name, value) in query {
			request = request.query(name, value);
		}

		async move {
			let envelope: PageEnvelope<T> = client.json(request, deadline).await?;

			Ok(Page {
				total: Some(envelope.total_records),
				records: envelope.records,
			})
		}
	};

	paging::collect(walk, id, fetch).await
}

/// What every settings read and write of Sonarr and Radarr shares. The records stay JSON values
/// as the app wrote them: a write sends back what was read with only the one change in it, so a
/// field this crate does not model is never lost.
pub(crate) mod raw {
	use octarr_core::actions::WritePermit;
	use serde_json::{Value, json};

	use crate::Instant;
	use crate::http::{Client, Error, Method, Request};
	use crate::settings_write::{ConfigSection, may_spend, operation, spend, target};

	/// A list the app returns whole, as JSON values. Never cached.
	pub(crate) async fn list(
		client: &Client,
		path: &str,
		deadline: Instant,
	) -> Result<Vec<Value>, Error> {
		client.json(Request::get(path), deadline).await
	}

	/// One record, as a JSON value. Never cached.
	pub(crate) async fn one(
		client: &Client,
		path: &str,
		deadline: Instant,
	) -> Result<Value, Error> {
		client.json(Request::get(path), deadline).await
	}

	/// The app's integer id of `record`.
	fn id_of(record: &Value) -> Option<i64> {
		record.get("id").and_then(Value::as_i64)
	}

	/// Replaces the config `section` with `body`, which names the section's id.
	pub(crate) async fn set_config(
		client: &Client,
		permit: &WritePermit,
		section: ConfigSection,
		body: &Value,
		deadline: Instant,
	) -> Result<(), Error> {
		let id = id_of(body).ok_or(Error::Invalid("a config section has an integer id"))?;
		let spend = spend(
			permit,
			operation::SET_CONFIG,
			client,
			(target::CONFIG, section.as_str()),
		)?;
		let request = Request::write(
			spend,
			Method::PUT,
			format!("/api/v3/config/{}/{id}", section.as_str()),
		)
		.json(body);

		client.send(request, deadline).await.map(drop)
	}

	/// Replaces indexer `id` with `body`.
	pub(crate) async fn update_indexer(
		client: &Client,
		permit: &WritePermit,
		id: i64,
		body: &Value,
		deadline: Instant,
	) -> Result<(), Error> {
		if id_of(body) != Some(id) {
			return Err(Error::Invalid("the indexer's body names another indexer"));
		}
		let spend = spend(
			permit,
			operation::UPDATE_INDEXER,
			client,
			(target::INDEXER, &id.to_string()),
		)?;
		let request =
			Request::write(spend, Method::PUT, format!("/api/v3/indexer/{id}")).json(body);

		client.send(request, deadline).await.map(drop)
	}

	/// Adds the indexer `body` describes, less any id it carries, and returns the id the app
	/// gave it.
	pub(crate) async fn create_indexer(
		client: &Client,
		permit: &WritePermit,
		body: &Value,
		deadline: Instant,
	) -> Result<Option<i64>, Error> {
		let name = body
			.get("name")
			.and_then(Value::as_str)
			.filter(|name| !name.is_empty())
			.ok_or(Error::Invalid("an indexer to create has a name"))?;
		let spend = spend(
			permit,
			operation::CREATE_INDEXER,
			client,
			(target::INDEXER, name),
		)?;
		let mut body = body.clone();
		if let Some(fields) = body.as_object_mut() {
			// The app gives the new indexer its own id
			fields.remove("id");
		}
		let request = Request::write(spend, Method::POST, "/api/v3/indexer").json(&body);
		let created: Value = client.json(request, deadline).await?;

		Ok(id_of(&created))
	}

	/// Puts the record at `path`, a series or a movie of `kind` with `id`, on profile
	/// `profile_id`: it is read, changed in that one field and sent back.
	pub(crate) async fn set_profile(
		client: &Client,
		permit: &WritePermit,
		(kind, id): (&str, i64),
		path: &str,
		profile_id: i64,
		deadline: Instant,
	) -> Result<(), Error> {
		let named = id.to_string();
		may_spend(permit, operation::MOVE_TO_PROFILE, client, (kind, &named))?;
		let mut record = one(client, path, deadline).await?;
		if id_of(&record) != Some(id) {
			return Err(Error::Invalid("the app answered with another record"));
		}
		let Some(fields) = record.as_object_mut() else {
			return Err(Error::Invalid("the record is not an object"));
		};
		fields.insert("qualityProfileId".to_owned(), json!(profile_id));
		let spend = spend(permit, operation::MOVE_TO_PROFILE, client, (kind, &named))?;
		let request = Request::write(spend, Method::PUT, path).json(&record);

		client.send(request, deadline).await.map(drop)
	}

	/// The releases a search of the app offers for what `query` names. Never cached.
	pub(crate) async fn releases(
		client: &Client,
		query: &[(&str, String)],
		deadline: Instant,
	) -> Result<Vec<Value>, Error> {
		let mut request = Request::get("/api/v3/release");
		for (name, value) in query {
			request = request.query(name, value);
		}

		client.json(request, deadline).await
	}

	/// Grabs the release `guid` that the indexer `indexer_id` offered.
	pub(crate) async fn grab_release(
		client: &Client,
		permit: &WritePermit,
		guid: &str,
		indexer_id: i64,
		deadline: Instant,
	) -> Result<(), Error> {
		if guid.is_empty() {
			return Err(Error::Invalid("a release to grab has a guid"));
		}
		let spend = spend(
			permit,
			operation::GRAB_RELEASE,
			client,
			(target::RELEASE, guid),
		)?;
		let body = json!({ "guid": guid, "indexerId": indexer_id });
		let request = Request::write(spend, Method::POST, "/api/v3/release").json(&body);

		client.send(request, deadline).await.map(drop)
	}

	/// Adds a webhook called `name` that posts to `url` on a grab, an import, an upgrade and a
	/// health issue.
	pub(crate) async fn register_webhook(
		client: &Client,
		permit: &WritePermit,
		name: &str,
		url: &str,
		deadline: Instant,
	) -> Result<(), Error> {
		if name.is_empty() {
			return Err(Error::Invalid("a webhook has a name"));
		}
		let spend = spend(
			permit,
			operation::REGISTER_WEBHOOK,
			client,
			(target::WEBHOOK, name),
		)?;
		let body = json!({
			"name": name,
			"implementation": "Webhook",
			"configContract": "WebhookSettings",
			"onGrab": true,
			"onDownload": true,
			"onUpgrade": true,
			"onHealthIssue": true,
			"fields": [
				{ "name": "url", "value": url },
				{ "name": "method", "value": 1 },
			],
		});
		let request = Request::write(spend, Method::POST, "/api/v3/notification").json(&body);

		client.send(request, deadline).await.map(drop)
	}
}
