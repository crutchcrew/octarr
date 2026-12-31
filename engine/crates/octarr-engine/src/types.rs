//! Writes the TypeScript types of what the engine's API sends into the app, where the pages read
//! the answers with them. `bun run types` at the root runs this test with the `ts` feature and
//! formats what it wrote; CI runs it too, and fails when the files in the repository differ.

use std::path::{Path, PathBuf};

use ts_rs::{Config, TS};

use crate::api::{AppsAnswer, ConfigAnswer, HomeAnswer, ServicesAnswer};

/// Where the types go: `OCTARR_TYPES_DIR`, or `@octarr/core`'s `src/api`.
fn target() -> PathBuf {
	std::env::var_os("OCTARR_TYPES_DIR").map_or_else(
		|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packages/core/src/api"),
		PathBuf::from,
	)
}

#[test]
fn write_the_api_types() -> Result<(), Box<dyn std::error::Error>> {
	let dir = target();
	// Every number the API sends fits a double: counts and Unix milliseconds
	let config = Config::new().with_large_int("number").with_out_dir(&dir);

	// A type that is gone takes its file with it
	if dir.is_dir() {
		for entry in std::fs::read_dir(&dir)? {
			let path = entry?.path();

			if path.extension().is_some_and(|extension| extension == "ts") {
				std::fs::remove_file(path)?;
			}
		}
	}

	AppsAnswer::export_all(&config)?;
	ServicesAnswer::export_all(&config)?;
	HomeAnswer::export_all(&config)?;
	ConfigAnswer::export_all(&config)?;
	crate::manage::SavedAnswer::export_all(&config)?;
	crate::manage::SaveAnswer::export_all(&config)?;
	crate::manage::TrialAnswer::export_all(&config)?;
	crate::manage::DiscoverAnswer::export_all(&config)?;
	octarr_core::actions::LedgerAnswer::export_all(&config)?;
	octarr_core::actions::ProposeAnswer::export_all(&config)?;
	octarr_core::actions::DecisionsAnswer::export_all(&config)?;
	octarr_core::actions::AnswerOutcome::export_all(&config)?;
	octarr_core::actions::OneTapAnswer::export_all(&config)?;
	octarr_core::service::ServiceError::export_all(&config)?;
	octarr_healer::HealerStatus::export_all(&config)?;
	octarr_healer::content::answers::ContentAnswer::export_all(&config)?;
	octarr_healer::content::answers::ContentDetail::export_all(&config)?;
	octarr_downloads::active::ActiveAnswer::export_all(&config)?;
	octarr_healer::web::answers::OverviewAnswer::export_all(&config)?;
	octarr_healer::web::answers::LibraryAnswer::export_all(&config)?;
	octarr_healer::web::preferences::Preferences::export_all(&config)?;
	octarr_healer::web::answers::QueueAnswer::export_all(&config)?;
	octarr_healer::web::answers::WebhookAnswer::export_all(&config)?;
	octarr_healer::explain::answers::IncidentsAnswer::export_all(&config)?;
	octarr_healer::explain::answers::IncidentDetail::export_all(&config)?;
	octarr_healer::explain::answers::ExplainAnswer::export_all(&config)?;
	octarr_healer::explain::answers::CompletenessAnswer::export_all(&config)?;
	octarr_healer::playbooks::imports::review::MappingView::export_all(&config)?;
	octarr_healer::playbooks::imports::review::MappingAnswer::export_all(&config)?;
	octarr_healer::DesiredView::export_all(&config)?;
	octarr_healer::RuntimeView::export_all(&config)?;
	octarr_healer::ChangesView::export_all(&config)?;
	octarr_healer::ClientsView::export_all(&config)?;
	octarr_healer::RestoreAnswer::export_all(&config)?;
	octarr_healer::AliasesView::export_all(&config)?;
	octarr_healer::ReleasesView::export_all(&config)?;
	octarr_healer::AskAnswer::export_all(&config)?;
	octarr_healer::playbooks::followup::web::TimelineAnswer::export_all(&config)?;
	octarr_healer::playbooks::followup::web::MergesAnswer::export_all(&config)?;
	octarr_healer::playbooks::followup::web::SpaceAnswer::export_all(&config)?;
	octarr_healer::playbooks::followup::web::OutcomesAnswer::export_all(&config)?;
	octarr_downloads::DownloadsStatus::export_all(&config)?;
	octarr_downloads::model::TransfersAnswer::export_all(&config)?;
	octarr_downloads::model::TransferAnswer::export_all(&config)?;

	Ok(())
}
