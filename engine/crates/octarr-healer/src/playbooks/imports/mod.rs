//! The import playbooks: a finished download the arr will not import by itself is imported, or
//! put to the owner in a single decision.
//!
//! The mapper ([`crate::import`]) works out a plan; [`dispatch`] turns it into proposals to the
//! action kernel, in order; the handlers here carry out what the kernel admits, through the arr's
//! import of chosen files, the release of a queue row with its data kept, and searches. Every write goes
//! through the kernel and the permit it lends, and every playbook records what it would do and
//! sends nothing until the owner sets its mode.
//!
//! | Playbook          | Class | What it does                                                   |
//! | ----------------- | ----- | -------------------------------------------------------------- |
//! | `import-files`    | A2    | Imports the files a plan maps with confidence                  |
//! | `import-early`    | A2    | Imports the finished files of a pack still downloading (switch) |
//! | `import-reviewed` | A3    | Imports the mapping the owner approved on its review page      |
//! | `import-release`  | A2    | Takes a download's row out of the queue, data kept             |
//! | `import-search`   | A2    | Searches for one episode again                                 |
//! | `import-refresh`  | A1    | Refreshes a series whose episode has no title yet              |
//!
//! An import is done when the episodes have their files, read back from the arr. The command's
//! own word counts for nothing: one marked failed whose files landed is done, and one marked
//! completed whose files are missing failed.

pub mod arr;
pub mod dispatch;
pub mod enrich;
pub mod handlers;
pub mod live;
#[cfg(any(test, feature = "e2e-rehearsal"))]
pub mod memory;
#[cfg(feature = "e2e-rehearsal")]
pub mod rehearsal;
pub mod review;
pub mod reviews;
pub mod verify;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use octarr_core::actions::{Class, Playbook, PlaybookMode};
use octarr_tentacles::sonarr::operation;

use self::arr::Arrs;
use self::handlers::{Command, Import, ImportKind, Polling, Release};
use self::reviews::Reviews;
use crate::settings::ImportPolicy;

/// Imports the files a plan maps with confidence.
pub const IMPORT: &str = "import-files";
/// Imports the finished files of a pack still downloading.
pub const IMPORT_EARLY: &str = "import-early";
/// Imports a mapping the owner approved.
pub const IMPORT_REVIEWED: &str = "import-reviewed";
/// Takes a download's row out of the arr's queue, its data kept.
pub const RELEASE: &str = "import-release";
/// Searches for one episode again.
pub const SEARCH: &str = "import-search";
/// Refreshes a series.
pub const REFRESH: &str = "import-refresh";

/// The import playbooks, by name, for the service to register. Each is the healer's own: what
/// its actions carry is a plan the healer made, never one a page or a script proposes.
#[must_use]
pub fn playbooks(
	arrs: &Arc<dyn Arrs>,
	reviews: &Arc<dyn Reviews>,
	policy: &ImportPolicy,
	polling: Polling,
) -> Vec<(&'static str, Playbook)> {
	let starts = policy.starts_in;
	// Without the switch the early import is off, and its handler refuses whatever a mode says
	let early = if policy.early_import {
		starts
	} else {
		PlaybookMode::Off
	};
	let import = |kind| Import::new(Arc::clone(arrs), Arc::clone(reviews), kind, polling);
	let own = |playbook: Playbook, mode| playbook.service_only().starts_in(mode);

	vec![
		(
			IMPORT,
			own(
				Playbook::new(
					"Import the mapped files of a download",
					Class::A2,
					import(ImportKind::Mapped),
				)
				.writes(operation::MANUAL_IMPORT)
				.replaces(),
				starts,
			),
		),
		(
			IMPORT_EARLY,
			own(
				Playbook::new(
					"Import the finished files of a pack still downloading",
					Class::A2,
					import(ImportKind::Early {
						allowed: policy.early_import,
					}),
				)
				.writes(operation::MANUAL_IMPORT)
				.replaces(),
				early,
			),
		),
		(
			IMPORT_REVIEWED,
			own(
				Playbook::new(
					"Import a mapping the owner reviewed",
					Class::A3,
					import(ImportKind::Reviewed),
				)
				.writes(operation::MANUAL_IMPORT)
				.replaces()
				// What it imports is the mapping the review page checked and kept, approved by a
				// person signed in: an approval before the review imports nothing
				.approved_in_person(),
				starts,
			),
		),
		(
			RELEASE,
			own(
				Playbook::new(
					"Release a download from the queue, keeping its data",
					Class::A2,
					Release::new(Arc::clone(arrs)),
				)
				.writes(operation::RELEASE),
				starts,
			),
		),
		(
			SEARCH,
			own(
				Playbook::new(
					"Search for one episode again",
					Class::A2,
					Command::search(Arc::clone(arrs)),
				)
				.writes(operation::SEARCH),
				starts,
			),
		),
		(
			REFRESH,
			own(
				Playbook::new(
					"Refresh a series whose episode has no title yet",
					Class::A1,
					Command::refresh(Arc::clone(arrs)),
				)
				.writes(operation::REFRESH),
				starts,
			),
		),
	]
}
