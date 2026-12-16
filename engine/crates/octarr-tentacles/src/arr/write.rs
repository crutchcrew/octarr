//! The writes Sonarr and Radarr take in one shape: grabbing a release a search found, taking a row
//! out of the queue, and the interactive search that lists the releases to grab from.
//!
//! Every write changes one thing and takes a `&WritePermit`. A permit is bound to one operation of
//! [`operation`], the app's instance and one target, which each function here derives from what
//! it sends: the queue row's id, the release's digest, the season. So a permit to grab one release
//! grabs no other, and a permit to take one row out of the queue removes nothing else.

use octarr_core::actions::{Target, WritePermit, WriteSpend};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use crate::Instant;
use crate::http::{Client, Error, Method, Request, or_default};

use super::models::QualityModel;

/// The operations of an arr: what a playbook declares with `Playbook::writes`, and what a permit
/// allows.
pub mod operation {
	/// Grab one release a search found.
	pub const GRAB: &str = "grab";
	/// Take one row out of the queue, with the flags the cause calls for.
	pub const REMOVE_FROM_QUEUE: &str = "remove_from_queue";
	/// Monitor one season of a series.
	pub const MONITOR_SEASON: &str = "monitor_season";
}

/// The kind of target a permit names a queue row by: the app's id of the row.
pub const QUEUE_ROW: &str = "queue_row";

/// The kind of target a permit names a release by: the digest of its indexer and its guid.
pub const RELEASE: &str = "release";

/// The kind of target a permit names a season by: `<series id>-<season number>`.
pub const SEASON: &str = "season";

/// The target of taking the queue row `id` out of the queue.
#[must_use]
pub fn queue_row_target(id: i64) -> Target {
	Target::new(QUEUE_ROW, id.to_string())
}

/// The target of grabbing the release `guid` of the indexer `indexer_id`: the SHA-256 of both, in
/// lower-case hex. A guid is often an address, with characters a target may not hold, so the
/// permit names its digest, which the tentacle derives again from what it sends.
#[must_use]
pub fn release_target(indexer_id: i64, guid: &str) -> Target {
	let digest = Sha256::digest(format!("{indexer_id}\n{guid}").as_bytes());
	let hex = digest
		.iter()
		.fold(String::with_capacity(64), |mut hex, byte| {
			use std::fmt::Write as _;
			let _ = write!(hex, "{byte:02x}");
			hex
		});

	Target::new(RELEASE, hex)
}

/// The target of monitoring the season `season` of the series `series_id`.
#[must_use]
pub fn season_target(series_id: i64, season: i64) -> Target {
	Target::new(SEASON, format!("{series_id}-{season}"))
}

/// How a row leaves the queue. Every flag is sent, always: the apps' defaults remove the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one flag of the app's own request, sent as the app names it"
)]
pub struct Removal {
	/// Remove the transfer from the download client, with its data.
	pub remove_from_client: bool,
	/// Block the release, so no search grabs it again.
	pub blocklist: bool,
	/// Keep the app from searching again by itself: the healer's planner decides when to look again.
	pub skip_redownload: bool,
	/// Move the transfer to the app's post-import category instead of removing it.
	pub change_category: bool,
}

/// One release an interactive search found. `ReleaseResource` in the API, as far as both apps
/// write it in one shape.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one of the app's own flags on a release, read as the app writes it"
)]
pub struct Release {
	/// The indexer's id of the release.
	pub guid: String,
	/// The app's id of the indexer.
	#[serde(default)]
	pub indexer_id: i64,
	/// The indexer's name.
	#[serde(default)]
	pub indexer: Option<String>,
	/// The release's title.
	#[serde(default)]
	pub title: Option<String>,
	/// Its size, in bytes.
	#[serde(default)]
	pub size: u64,
	/// Whether the app would grab it.
	#[serde(default)]
	pub approved: bool,
	/// Whether the app refuses it.
	#[serde(default)]
	pub rejected: bool,
	/// Why it refuses it.
	#[serde(default, deserialize_with = "or_default")]
	pub rejections: Vec<serde_json::Value>,
	/// Whether the app may hand it to a client now.
	#[serde(default)]
	pub download_allowed: bool,
	/// Whether it holds a whole season.
	#[serde(default)]
	pub full_season: bool,
	/// The season it is of.
	#[serde(default)]
	pub season_number: Option<i64>,
	/// The episodes it holds, by number in the season.
	#[serde(default, deserialize_with = "or_default")]
	pub episode_numbers: Vec<i64>,
	/// Its quality.
	#[serde(default)]
	pub quality: Option<QualityModel>,
	/// Its custom-format score.
	#[serde(default)]
	pub custom_format_score: i64,
	/// The seeders its indexer reports.
	#[serde(default)]
	pub seeders: Option<u32>,
	/// The torrent's hash, where the indexer tells.
	#[serde(default)]
	pub info_hash: Option<String>,
}

impl Release {
	/// What grabbing this release is aimed at.
	#[must_use]
	pub fn target(&self) -> Target {
		release_target(self.indexer_id, &self.guid)
	}

	/// The reasons the app refuses it, as text.
	#[must_use]
	pub fn rejection_texts(&self) -> Vec<String> {
		self.rejections
			.iter()
			.map(|rejection| match rejection {
				serde_json::Value::String(text) => text.clone(),
				other => other
					.get("reason")
					.and_then(serde_json::Value::as_str)
					.map_or_else(|| other.to_string(), str::to_owned),
			})
			.collect()
	}
}

/// One request's spend: `operation` at the app `client` names, aimed at `target`.
fn spend(
	permit: &WritePermit,
	operation: &str,
	client: &Client,
	target: &Target,
) -> Result<WriteSpend, Error> {
	permit
		.take(operation, &client.id().instance, (&target.kind, &target.id))
		.map_err(|refusal| Error::Invalid(refusal.as_str()))
}

/// The releases a search for `query` finds, read from the app's cache of the indexers' answers.
pub(crate) async fn releases(
	client: &Client,
	query: &[(&str, i64)],
	deadline: Instant,
) -> Result<Vec<Release>, Error> {
	let mut request = Request::get("/api/v3/release");

	for (name, value) in query {
		request = request.query(name, value);
	}

	client.json(request, deadline).await
}

/// Grabs the release `guid` of the indexer `indexer_id`, which a search within the app's cache
/// window found. What the app answers is not read: whether it was grabbed is read back from the
/// queue.
pub(crate) async fn grab(
	client: &Client,
	permit: &WritePermit,
	indexer_id: i64,
	guid: &str,
	deadline: Instant,
) -> Result<(), Error> {
	if guid.is_empty() {
		return Err(Error::Invalid("a release to grab has a guid"));
	}
	let spend = spend(
		permit,
		operation::GRAB,
		client,
		&release_target(indexer_id, guid),
	)?;
	let request = Request::write(spend, Method::POST, "/api/v3/release")
		.json(&json!({ "guid": guid, "indexerId": indexer_id }));

	client.send(request, deadline).await.map(drop)
}

/// Takes the row `id` out of the queue, every flag of `removal` sent as it is.
pub(crate) async fn remove_from_queue(
	client: &Client,
	permit: &WritePermit,
	id: i64,
	removal: Removal,
	deadline: Instant,
) -> Result<(), Error> {
	let spend = spend(
		permit,
		operation::REMOVE_FROM_QUEUE,
		client,
		&queue_row_target(id),
	)?;
	let request = Request::write(spend, Method::DELETE, format!("/api/v3/queue/{id}"))
		.query("removeFromClient", removal.remove_from_client)
		.query("blocklist", removal.blocklist)
		.query("skipRedownload", removal.skip_redownload)
		.query("changeCategory", removal.change_category);

	client.send(request, deadline).await.map(drop)
}

/// Whether `permit` would take a request of `operation` at `client`'s app aimed at `target`,
/// spending nothing: before a read that comes ahead of the write.
pub(crate) fn may_spend(
	permit: &WritePermit,
	operation: &str,
	client: &Client,
	target: &Target,
) -> Result<(), Error> {
	permit
		.check(operation, &client.id().instance, (&target.kind, &target.id))
		.map_err(|refusal| Error::Invalid(refusal.as_str()))
}

/// The same as [`spend`], for the tentacles that build their own write.
pub(crate) fn take(
	permit: &WritePermit,
	operation: &str,
	client: &Client,
	target: &Target,
) -> Result<WriteSpend, Error> {
	spend(permit, operation, client, target)
}
