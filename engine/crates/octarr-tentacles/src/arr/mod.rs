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
