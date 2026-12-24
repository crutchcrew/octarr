//! What follows an import: the media server shows the file under the right title and keeps its
//! artwork, the live TV guide shows its episodes by their covers, the subtitles are there, the request that asked for it says so, a series folded
//! into another upstream ends up whole, and the download clients hold no space the library no
//! longer needs.
//!
//! The [`job`] reads and judges; every write it would make is a proposal to the action kernel,
//! through one of the playbooks [`register`] adds. Each starts in observe until its owner gives
//! it a mode, so nothing is sent until then. The [`web`] routes serve what the pass found, and
//! [`verdicts`] shares healer's verdict on each transfer with the services that list them.

mod covers;
pub mod handlers;
pub mod hook;
pub mod job;
pub mod settings;
pub mod store;
pub mod transfers;
pub mod verdicts;
pub mod web;

use std::sync::Arc;

use octarr_core::actions::{Class, Playbook, PlaybookMode};
use octarr_core::service::{Context, MountError};
use octarr_tentacles::{bazarr, download, jellyfin, sonarr};

use self::handlers::{
	GuideCover, ImageRefresh, MergeImport, MergeRetire, PathRefresh, SpaceRemoval, SubtitleSearch,
	SwarmSwap,
};
use self::hook::HookClient;
use self::settings::OutcomeSettings;
use crate::service::Shared;

pub use self::job::OUTCOMES_JOB;

/// A path update in the media server for a file it does not list.
pub const JELLYFIN_REFRESH: &str = "jellyfin-refresh";
/// An image refresh of one item that has no picture.
pub const JELLYFIN_IMAGES: &str = "jellyfin-images";
/// The cover of an episode, given to an airing of it in the live TV guide.
pub const JELLYFIN_GUIDE_COVERS: &str = "jellyfin-guide-covers";
/// A subtitle search for one episode or movie.
pub const BAZARR_SEARCH: &str = "bazarr-search";
/// The import of a removed series' files into the one that took its place.
pub const MERGE_IMPORT: &str = "merge-import";
/// The removal of the removed series from the arr, its files kept.
pub const MERGE_RETIRE: &str = "merge-retire";
/// The removal of a transfer the library no longer needs, with its data.
pub const SPACE_REMOVE: &str = "space-remove";
/// The removal of a slow transfer once a faster one of the same release took its place.
pub const SWARM_SWAP: &str = "swarm-swap";

/// What the outcome pass works with.
#[derive(Debug, Default)]
pub struct Outcomes {
	pub settings: OutcomeSettings,
	pub hook: HookClient,
}

impl Outcomes {
	#[must_use]
	pub fn new(settings: OutcomeSettings) -> Self {
		Self {
			settings,
			hook: HookClient,
		}
	}
}

/// Adds the outcome playbooks to the kernel, each observing until its owner gives it a mode.
/// Only the outcome pass proposes them: a proposal of one from outside the service is refused.
///
/// # Errors
///
/// When the kernel refuses one.
pub fn register(
	context: &Context,
	shared: &Arc<Shared>,
	outcomes: &Arc<Outcomes>,
) -> Result<(), MountError> {
	let add = |name: &str, playbook: Playbook| {
		context
			.actions()
			.register(
				name,
				playbook.starts_in(PlaybookMode::Observe).service_only(),
			)
			.map_err(|error| MountError(format!("the playbook {name} was not added: {error}")))
	};
	let context = || context.clone();

	add(
		JELLYFIN_REFRESH,
		Playbook::new(
			"Tell the media server about a file",
			Class::A1,
			PathRefresh { context: context() },
		)
		.writes(jellyfin::operation::MEDIA_UPDATED),
	)?;
	add(
		JELLYFIN_IMAGES,
		Playbook::new(
			"Fetch an item's artwork again",
			Class::A1,
			ImageRefresh { context: context() },
		)
		.writes(jellyfin::operation::REFRESH_ITEM),
	)?;
	add(
		JELLYFIN_GUIDE_COVERS,
		Playbook::new(
			"Show an episode in the live TV guide by its cover",
			Class::A1,
			GuideCover { context: context() },
		)
		.writes(jellyfin::operation::SET_PRIMARY_IMAGE),
	)?;
	add(
		BAZARR_SEARCH,
		Playbook::new(
			"Search for a missing subtitle",
			Class::A1,
			SubtitleSearch { context: context() },
		)
		.writes(bazarr::operation::SEARCH_SUBTITLES),
	)?;
	add(
		MERGE_IMPORT,
		Playbook::new(
			"Import a removed series' files into the series that took its place",
			Class::A3,
			MergeImport { context: context() },
		)
		.writes(sonarr::operation::MANUAL_IMPORT)
		// Files placed into another series: approved by a person on the page, not a token
		.approved_in_person(),
	)?;
	add(
		MERGE_RETIRE,
		Playbook::new(
			"Remove a merged series, keeping its files",
			Class::A3,
			MergeRetire { context: context() },
		)
		.writes(sonarr::operation::REMOVE_SERIES_KEEP_FILES)
		.destructive(),
	)?;
	add(
		SPACE_REMOVE,
		Playbook::new(
			"Remove a transfer the library no longer needs",
			Class::A3,
			SpaceRemoval {
				context: context(),
				shared: Arc::clone(shared),
				outcomes: Arc::clone(outcomes),
			},
		)
		.writes(download::operation::REMOVE_WITH_DATA)
		.destructive()
		.replaces(),
	)?;
	add(
		SWARM_SWAP,
		Playbook::new(
			"Drop a slow transfer for a faster copy of the same release",
			Class::A3,
			SwarmSwap { context: context() },
		)
		.writes(download::operation::REMOVE_WITH_DATA)
		.destructive()
		.replaces(),
	)
}
