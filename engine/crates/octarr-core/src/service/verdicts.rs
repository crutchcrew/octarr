//! What one service says about another's things, read-only: the verdicts a service keeps on
//! transfers, for a service that lists them.
//!
//! A service never reads another's tables and never depends on its crate. The service that knows
//! something [provides](Verdicts::provide) a [`VerdictSource`] while it mounts; a service that
//! shows transfers asks the shared [`Verdicts`] for the ones it lists. With no source, or a source
//! whose service is off, the answer is empty and the page shows the transfer without a verdict.
//!
//! ```
//! use octarr_core::service::verdicts::{
//!     TransferVerdict, VerdictKind, VerdictSource, Verdicts,
//! };
//! use octarr_core::service::BoxFuture;
//!
//! struct Known;
//!
//! impl VerdictSource for Known {
//!     fn transfers<'a>(&'a self, ids: &'a [String]) -> BoxFuture<'a, Vec<TransferVerdict>> {
//!         Box::pin(async move {
//!             ids.iter()
//!                 .map(|id| TransferVerdict::new(id, VerdictKind::Healthy, "Tracked and well."))
//!                 .collect()
//!         })
//!     }
//! }
//!
//! # tokio::runtime::Builder::new_current_thread().build().map(|runtime| runtime.block_on(async {
//! let verdicts = Verdicts::default();
//! assert!(verdicts.of(&["a".repeat(40)]).await.is_empty());
//!
//! verdicts.provide("healer", Known);
//! assert_eq!(verdicts.of(&["A".repeat(40)]).await.len(), 1);
//! # })).ok();
//! ```

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use serde::Serialize;

use super::BoxFuture;

/// The most transfers one ask names: a page lists a few hundred at most.
pub const MAX_ASKED: usize = 5_000;

/// What a service makes of one transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-verdicts.ts"))]
pub enum VerdictKind {
	/// It is for an item that is tracked, and nothing is wrong with it.
	Healthy,
	/// Finished, and being imported.
	Importing,
	/// Every file it brought in now comes from another download.
	Superseded,
	/// Nothing in the library comes from it.
	Orphan,
	/// Imported as a copy, so its data is on disk twice.
	Copied,
	/// Healthy but slow, while a faster release exists.
	SlowSwarm,
	/// It collects strikes and is removed at its deadline unless it recovers.
	Dead,
	/// Its content is not what its name says.
	Fake,
	/// Finished, and the arr refuses to import it.
	BlockedImport,
}

impl VerdictKind {
	/// The word it is stored and shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Healthy => "healthy",
			Self::Importing => "importing",
			Self::Superseded => "superseded",
			Self::Orphan => "orphan",
			Self::Copied => "copied",
			Self::SlowSwarm => "slow_swarm",
			Self::Dead => "dead",
			Self::Fake => "fake",
			Self::BlockedImport => "blocked_import",
		}
	}

	/// The kind stored under `word`.
	#[must_use]
	pub fn parse(word: &str) -> Option<Self> {
		[
			Self::Healthy,
			Self::Importing,
			Self::Superseded,
			Self::Orphan,
			Self::Copied,
			Self::SlowSwarm,
			Self::Dead,
			Self::Fake,
			Self::BlockedImport,
		]
		.into_iter()
		.find(|kind| kind.as_str() == word)
	}
}

/// A page of octarr a verdict links to: an incident, a decision, an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-verdicts.ts"))]
pub struct VerdictLink {
	/// What the link says.
	pub label: String,
	/// A path inside octarr, never an address elsewhere.
	pub href: String,
}

impl VerdictLink {
	/// A link to `href`, which must be a path of octarr's own (`/…`, not `//…`); `None` for
	/// anything else.
	#[must_use]
	pub fn new(label: impl Into<String>, href: impl Into<String>) -> Option<Self> {
		let href = href.into();
		let own = href.starts_with('/') && !href.starts_with("//") && !href.contains('\\');

		own.then(|| Self {
			label: label.into(),
			href,
		})
	}
}

/// The strikes a dead transfer has collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-verdicts.ts"))]
pub struct StrikeCount {
	pub count: u32,
	/// When it is removed unless it recovers, in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub deadline_at: i64,
}

/// One service's verdict on one transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "core-verdicts.ts"))]
pub struct TransferVerdict {
	/// The transfer's id as its client lists it, in lower case: a torrent's hash.
	pub id: String,
	pub verdict: VerdictKind,
	/// One sentence on why.
	pub summary: String,
	/// The episodes or the movie it is for.
	pub items: Vec<VerdictLink>,
	pub strikes: Option<StrikeCount>,
	/// The incident about it.
	pub incident: Option<VerdictLink>,
	/// The decision about it, open or taken.
	pub decision: Option<VerdictLink>,
	/// The service that said it.
	pub by: String,
}

impl TransferVerdict {
	/// `verdict` on the transfer `id`, with nothing linked.
	#[must_use]
	pub fn new(id: &str, verdict: VerdictKind, summary: impl Into<String>) -> Self {
		Self {
			id: id.to_ascii_lowercase(),
			verdict,
			summary: summary.into(),
			items: Vec::new(),
			strikes: None,
			incident: None,
			decision: None,
			by: String::new(),
		}
	}
}

/// What a service that keeps verdicts answers with. It reads only its own records, and an ask
/// it can't answer is an empty answer: a verdict is never worth failing a page for.
pub trait VerdictSource: Send + Sync + 'static {
	/// The verdicts it holds on the transfers `ids`, lower case, each once. Ids it knows
	/// nothing about are left out.
	fn transfers<'a>(&'a self, ids: &'a [String]) -> BoxFuture<'a, Vec<TransferVerdict>>;
}

/// The verdicts every service shares, one board for the engine: the [`Context`] of each
/// service reaches the same one.
///
/// [`Context`]: super::Context
#[derive(Clone, Default)]
pub struct Verdicts {
	sources: Arc<RwLock<BTreeMap<&'static str, Arc<dyn VerdictSource>>>>,
}

impl fmt::Debug for Verdicts {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let sources = self.sources.read().unwrap_or_else(PoisonError::into_inner);

		f.debug_struct("Verdicts")
			.field("sources", &sources.keys().collect::<Vec<_>>())
			.finish()
	}
}

impl Verdicts {
	/// Makes `source` the verdicts of the service `by`, in place of any it gave before.
	pub fn provide(&self, by: &'static str, source: impl VerdictSource) {
		self.sources
			.write()
			.unwrap_or_else(PoisonError::into_inner)
			.insert(by, Arc::new(source));
	}

	/// Whether any service gives verdicts.
	#[must_use]
	pub fn any(&self) -> bool {
		!self
			.sources
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.is_empty()
	}

	/// Every verdict on the transfers `ids`, by any service, in the order of the services' ids.
	/// The ids are matched without regard to case; past [`MAX_ASKED`] the rest are not asked.
	pub async fn of(&self, ids: &[String]) -> Vec<TransferVerdict> {
		let sources: Vec<(&'static str, Arc<dyn VerdictSource>)> = self
			.sources
			.read()
			.unwrap_or_else(PoisonError::into_inner)
			.iter()
			.map(|(by, source)| (*by, Arc::clone(source)))
			.collect();

		if sources.is_empty() {
			return Vec::new();
		}

		let mut asked: Vec<String> = ids
			.iter()
			.take(MAX_ASKED)
			.map(|id| id.to_ascii_lowercase())
			.collect();
		asked.sort_unstable();
		asked.dedup();
		let mut verdicts = Vec::new();

		for (by, source) in sources {
			for mut verdict in source.transfers(&asked).await {
				verdict.id.make_ascii_lowercase();

				if asked.binary_search(&verdict.id).is_ok() {
					by.clone_into(&mut verdict.by);
					verdicts.push(verdict);
				}
			}
		}

		verdicts
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	struct Fixed(Vec<TransferVerdict>);

	impl VerdictSource for Fixed {
		fn transfers<'a>(&'a self, _ids: &'a [String]) -> BoxFuture<'a, Vec<TransferVerdict>> {
			Box::pin(async move { self.0.clone() })
		}
	}

	#[tokio::test]
	async fn answers_only_for_the_transfers_asked_and_says_by_whom() {
		let verdicts = Verdicts::default();
		let asked = "ab".repeat(20);
		let other = "cd".repeat(20);

		verdicts.provide(
			"healer",
			Fixed(vec![
				TransferVerdict::new(&asked.to_ascii_uppercase(), VerdictKind::Superseded, "x"),
				TransferVerdict::new(&other, VerdictKind::Orphan, "y"),
			]),
		);
		let answer = verdicts.of(&[asked.to_ascii_uppercase()]).await;

		assert_eq!(answer.len(), 1);
		assert_eq!(answer[0].id, asked);
		assert_eq!(answer[0].by, "healer");
		assert_eq!(answer[0].verdict, VerdictKind::Superseded);
	}

	#[tokio::test]
	async fn with_no_source_there_is_no_verdict() {
		let verdicts = Verdicts::default();

		assert!(!verdicts.any());
		assert_eq!(verdicts.of(&["ab".repeat(20)]).await, Vec::new());
	}

	#[test]
	fn a_link_stays_inside_octarr() {
		assert!(VerdictLink::new("Decision", "/decisions/?id=1").is_some());
		assert!(VerdictLink::new("Elsewhere", "https://example.invalid/").is_none());
		assert!(VerdictLink::new("Elsewhere", "//example.invalid/").is_none());
		assert!(VerdictLink::new("Elsewhere", "/\\example.invalid").is_none());
	}

	#[test]
	fn every_kind_reads_back_from_its_word() {
		for kind in [
			VerdictKind::Healthy,
			VerdictKind::Dead,
			VerdictKind::BlockedImport,
		] {
			assert_eq!(VerdictKind::parse(kind.as_str()), Some(kind));
		}
		assert_eq!(VerdictKind::parse("nothing"), None);
	}
}
