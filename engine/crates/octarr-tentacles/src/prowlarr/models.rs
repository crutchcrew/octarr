//! Prowlarr's records, as far as octarr reads them.
//!
//! Checked against the `OpenAPI` file of API v1 and the resource classes in Prowlarr's source at
//! the tag `v3.1.0.5799`. The same fields are in the files of 1.37, 2.7 and 3.2. A model holds
//! the fields a search needs to know about an indexer and ignores the rest. An indexer's own
//! settings, where its credentials are, are never read. Only an id is required: any other field
//! that is missing or null reads as empty, so one odd record does not fail a whole list.

use serde::{Deserialize, Serialize};

use crate::arr::DownloadProtocol;
use crate::http::{or_default, tolerant_enum};
use crate::time::{Timestamp, lenient};

/// How long Prowlarr disables an indexer for after a failure, in seconds, by escalation level.
/// `EscalationBackOff.Periods` in Prowlarr's source, the same at 1.37 and at 3.2.
const BACK_OFF_SECONDS: [i64; 10] = [0, 60, 300, 900, 1800, 3600, 10800, 21600, 43200, 86400];

tolerant_enum! {
	/// Who may use an indexer. `IndexerPrivacy` in the API.
	pub enum IndexerPrivacy {
		/// Anyone.
		Public => "public",
		/// Anyone with an account, which is open to all.
		SemiPrivate => "semiPrivate",
		/// Members only.
		Private => "private",
	}
}

tolerant_enum! {
	/// How bad a health check's finding is. `HealthCheckResult` in the API.
	pub enum HealthCheckResult {
		/// Nothing wrong.
		Ok => "ok",
		/// Worth knowing.
		Notice => "notice",
		/// Something works badly.
		Warning => "warning",
		/// Something does not work.
		Error => "error",
	}
}

/// One indexer. `IndexerResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Indexer {
	/// Prowlarr's id of the indexer.
	pub id: i64,
	/// The name the user gave it.
	#[serde(default)]
	pub name: Option<String>,
	/// Whether Prowlarr uses it. `enable` in the API.
	#[serde(default, rename = "enable")]
	pub enabled: bool,
	/// How its releases are downloaded.
	#[serde(default)]
	pub protocol: DownloadProtocol,
	/// Who may use it.
	#[serde(default)]
	pub privacy: IndexerPrivacy,
	/// Its priority, from 1, the highest, to 50.
	#[serde(default)]
	pub priority: i64,
	/// The ids of its tags.
	#[serde(default, deserialize_with = "or_default")]
	pub tags: Vec<i64>,
	/// The name of the definition it was made from.
	#[serde(default)]
	pub definition_name: Option<String>,
	/// Whether it has a feed of new releases.
	#[serde(default)]
	pub supports_rss: bool,
	/// Whether it can be searched.
	#[serde(default)]
	pub supports_search: bool,
	/// The app profile that says which apps it is synced to.
	#[serde(default)]
	pub app_profile_id: i64,
	/// When it was added to Prowlarr.
	#[serde(default, deserialize_with = "lenient")]
	pub added: Option<Timestamp>,
}

/// The back-off of one indexer that failed. `IndexerStatusResource` in the API.
///
/// The record has no id of its own in the API: the indexer's id names it, and is the one field
/// it must have.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexerStatus {
	/// The indexer it is about.
	pub indexer_id: i64,
	/// Until when Prowlarr does not ask the indexer.
	#[serde(default, deserialize_with = "lenient")]
	pub disabled_till: Option<Timestamp>,
	/// When the indexer first failed in this run of failures.
	#[serde(default, deserialize_with = "lenient")]
	pub initial_failure: Option<Timestamp>,
	/// When the indexer last failed.
	#[serde(default, deserialize_with = "lenient")]
	pub most_recent_failure: Option<Timestamp>,
}

impl IndexerStatus {
	/// Whether Prowlarr still holds the indexer back at `now`.
	#[must_use]
	pub fn disabled_at(&self, now: Timestamp) -> bool {
		self.disabled_till.is_some_and(|till| till > now)
	}

	/// How far the failures have escalated, from 1 for a first failure up to 9, worked out from
	/// the length of the back-off.
	///
	/// Prowlarr keeps an escalation level per indexer and does not send it. The level sets how
	/// long the indexer is disabled for at each failure, so it reads back from the time between
	/// the last failure and the end of the back-off: one minute at level 1, a day at level 9.
	/// `None` when either time is missing, or the back-off is shorter than a minute.
	///
	/// The answer is too low in one case. For the first 15 minutes after it starts, Prowlarr
	/// disables an indexer for 5 minutes at most, whatever its level, and that reads as level 2.
	#[must_use]
	pub fn escalation_level(&self) -> Option<u8> {
		let back_off = self
			.disabled_till?
			.duration_since(self.most_recent_failure?);
		// The two times are written from one clock reading, and half a second absorbs any rounding
		// on the way here
		let seconds = (back_off.as_millis() + 500).div_euclid(1000);
		let level = BACK_OFF_SECONDS
			.iter()
			.rposition(|&period| i128::from(period) <= seconds)?;

		// Level 0 is an indexer that has not failed, which has no back-off to read
		u8::try_from(level).ok().filter(|&level| level > 0)
	}
}

/// One finding of Prowlarr's health checks. `HealthResource` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheck {
	/// The check that found it, such as `IndexerStatusCheck`.
	#[serde(default)]
	pub source: Option<String>,
	/// How bad it is. `type` in the API.
	#[serde(default, rename = "type")]
	pub result: HealthCheckResult,
	/// What is wrong, in words.
	#[serde(default)]
	pub message: Option<String>,
	/// Where Prowlarr's wiki explains it.
	#[serde(default)]
	pub wiki_url: Option<String>,
}
