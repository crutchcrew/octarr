//! The release playbooks: what the healer does when no release the profile accepts exists.
//!
//! Each pass reads a few wanted items and what a search offers for each. A dead end is kept
//! with when it began and the searches that saw it, grouped with others by the rules that block
//! them into profile advice, and handed to the stopgap policy. A grab is an action of one of the
//! grab playbooks, so it is shadowed while the playbook observes and asks the owner where its
//! class says so. Every grab the playbooks make is held open until the files it imported prove
//! to have audio in the language the title was made in; files without such a track reopen it.

pub(crate) mod offers;
pub(crate) mod plan;
pub(crate) mod store;
pub(crate) mod web;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use octarr_core::actions::{OutcomeKind, Status};

use crate::cause::Cause;
use crate::import::EpisodeKey;
use crate::release::{
	Expectation, FileFacts, MIN_SEEDERS, Offer, Standing, advise, check, language_code, standing,
};
use crate::titles::{AliasSource, AliasTable, Show};

use crate::reconcile::Pass;
use crate::reconcile::fleet::{ReleaseItem, ShowRead};
use crate::reconcile::follow::{Followed, follow};
use crate::reconcile::store as incidents;
use crate::reconcile::write::FleetWrite;

use self::offers::OfferMeta;
use self::plan::{DeadEndState, Grab, Next, SEARCH_MEMORY};
use self::store::{AdviceRow, DeadEndRow, ForcedGrabRow, OfferRow, StopgapRow};

/// How many wanted items one pass searches.
pub(crate) const ITEMS_PER_PASS: usize = 10;

/// The prefix of a forced grab's key while it waits for the owner's decision.
pub(crate) const DECISION_PREFIX: &str = "decision:";

/// The prefix of a forced grab's incident.
pub(crate) const FORCED_PREFIX: &str = "forced:";

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReleaseOutcome {
	pub dead_ends: usize,
	pub proposed: Vec<String>,
	pub verified: usize,
	pub reopened: usize,
}

fn key(id: i64) -> EpisodeKey {
	u64::try_from(id).unwrap_or(0)
}

/// The library's titles and the aliases the owner and the grabs added.
async fn alias_table(pass: &Pass<'_>, shows: &[ShowRead]) -> Result<AliasTable<u64>, String> {
	let mut table = AliasTable::new();
	for show in shows {
		table.upsert_show(Show {
			id: key(show.id),
			title: show.title.clone(),
			years: None,
			last_season: None,
		});
	}
	for alias in store::aliases(pass.db)
		.await
		.map_err(|error| error.to_string())?
	{
		let source = if alias.source == "learned" {
			AliasSource::Learned
		} else {
			AliasSource::Owner
		};
		table.add_alias(&key(alias.series_id), &alias.title, source);
	}
	Ok(table)
}

fn offer_rows(
	item: &ReleaseItem,
	offers: &[Offer],
	meta: &[OfferMeta],
	shows: &[ShowRead],
	aliases: &AliasTable<u64>,
) -> Vec<OfferRow> {
	offers
		.iter()
		.zip(meta)
		.map(|(offer, meta)| OfferRow {
			covers: offer
				.holds()
				.into_iter()
				.filter_map(|episode| i64::try_from(episode).ok())
				.collect(),
			out_of_scope: plan::out_of_scope(item, offer, meta),
			collision: plan::collision(item, offer, shows, aliases),
			guid: offer.guid.clone(),
			title: offer.title.clone(),
			indexer_id: meta.indexer_id,
			size: offer.size,
			seeders: match offer.seeders {
				crate::release::Seeders::Count(count) => Some(count),
				_ => None,
			},
			broken: offer
				.override_rules()
				.map(|rules| rules.iter().map(|rule| rule.as_str().to_owned()).collect()),
		})
		.collect()
}

/// The dead end's history, carried on by this search.
fn carried(prior: Option<&DeadEndRow>, now: i64) -> DeadEndState {
	let memory = i64::try_from(SEARCH_MEMORY.as_secs()).unwrap_or(i64::MAX);
	let mut searches: Vec<i64> = prior
		.map_or_default(|row| row.searches.clone())
		.into_iter()
		.filter(|at| now - at <= memory)
		.collect();
	searches.push(now);
	DeadEndState {
		since: prior.map_or(now, |row| row.since),
		searches,
		fill_now: prior.is_some_and(|row| row.fill_now),
	}
}

/// Whether the kernel's answer leaves a grab that may land.
pub(crate) const fn may_land(result: OutcomeKind) -> bool {
	matches!(
		result,
		OutcomeKind::Succeeded
			| OutcomeKind::NeedsDecision
			| OutcomeKind::Unverified
			| OutcomeKind::AlreadyDone
	)
}

/// Records a proposed grab: in the stopgap ledger when it breaks rules, and as a forced grab
/// held open for its file check.
async fn record(
	pass: &Pass<'_>,
	item: &ReleaseItem,
	grab: &Grab,
	action_id: &str,
) -> Result<(), String> {
	let now = pass.now;
	let title = match &grab.write {
		FleetWrite::GrabRelease { title, .. } => title.clone(),
		_ => String::new(),
	};
	if !grab.broken.is_empty() {
		store::add_stopgap(
			pass.db,
			StopgapRow {
				key: action_id.to_owned(),
				app: item.app.clone(),
				item: item.scope.clone(),
				release_title: title,
				broken: grab.broken.clone(),
				grabbed_at: now,
				checked_at: None,
				retired_at: None,
				action_id: Some(action_id.to_owned()),
			},
		)
		.await
		.map_err(|error| error.to_string())?;
	}
	if grab.forced {
		let episodes = match &grab.write {
			FleetWrite::GrabRelease { episodes, .. } => episodes.clone(),
			_ => Vec::new(),
		};
		hold_forced(
			pass.db,
			ForcedGrabRow {
				action_id: action_id.to_owned(),
				app: item.app.clone(),
				item: item.scope.clone(),
				episodes,
				original_language: item.original_language.clone(),
				runtime_minutes: item.runtime_minutes,
				state: "waiting".to_owned(),
				reason: Some("its files are not imported yet".to_owned()),
				opened_at: now,
				checked_at: None,
				closed_at: None,
				write: grab.write.params(),
			},
			&item.title,
		)
		.await
		.map_err(|error| error.to_string())?;
	}
	Ok(())
}

/// The id a grab is followed by: its action, or, while it waits for the owner, its decision.
pub(crate) fn followed_by(answer: &octarr_core::actions::Outcome) -> Option<String> {
	answer.action_id.clone().or_else(|| {
		answer
			.decision_id
			.as_ref()
			.map(|id| format!("{DECISION_PREFIX}{id}"))
	})
}

/// Holds a forced grab open for its file check, with an incident until the check closes it:
/// the same for a grab a pass made and one the owner asked for.
pub(crate) async fn hold_forced(
	db: &octarr_core::db::ServiceDatabase,
	row: ForcedGrabRow,
	title: &str,
) -> Result<(), octarr_core::db::DbError> {
	let incident = format!("{FORCED_PREFIX}{}", row.action_id);
	let now = row.opened_at;
	store::add_forced_grab(db, row).await?;
	incidents::open_incident(
		db,
		&incident,
		Cause::UnverifiedFile.id(),
		&format!("A forced grab for {title} waits for its file check"),
		"It stays open until each imported file proves to have audio in the language it was made in.",
		now,
	)
	.await
	.map(|_| ())
}

/// One item: where it stands, and what the playbooks do about it.
async fn item_pass(
	pass: &Pass<'_>,
	item: &ReleaseItem,
	aliases: &AliasTable<u64>,
	shows: &[ShowRead],
	outcome: &mut ReleaseOutcome,
) -> Result<Standing, String> {
	let now = pass.now / 1000;
	let capabilities = offers::capabilities(item.arr, item.version.as_deref());
	let (offers, meta) = offers::offers(capabilities, &item.releases);
	let standing = standing(&offers, MIN_SEEDERS);
	let prior = store::dead_end_of(pass.db, item.app.clone(), item.scope.clone())
		.await
		.map_err(|error| error.to_string())?;
	let state = matches!(standing, Standing::DeadEnd(_)).then(|| carried(prior.as_ref(), now));
	let open = store::grab_open(pass.db, item.app.clone(), item.scope.clone())
		.await
		.map_err(|error| error.to_string())?;
	let next = if open {
		Next::Wait("a grab for it is waiting for its file check".to_owned())
	} else {
		plan::decide(
			item,
			&offers,
			&meta,
			&standing,
			state.as_ref(),
			aliases,
			shows,
			capabilities,
			now,
		)
	};
	let mut words = next.words();
	if let Next::Grab(grab) = &next {
		let answer = pass
			.submit(grab.spec, &grab.write, grab.description.clone())
			.await?;
		if answer.result == OutcomeKind::Shadow {
			words = format!("observed (the playbook is in observe): {words}");
		}
		if answer.result == OutcomeKind::NeedsDecision {
			words = format!("waiting for the owner's decision: {words}");
		}
		// A grab that waits for the owner is followed through its decision to the action
		if let Some(id) = followed_by(&answer) {
			outcome.proposed.push(id.clone());
			if may_land(answer.result) {
				record(pass, item, grab, &id).await?;
			}
		}
	}

	match state {
		Some(state) => {
			outcome.dead_ends += 1;
			store::save_dead_end(
				pass.db,
				DeadEndRow {
					app: item.app.clone(),
					item: item.scope.clone(),
					title: item.title.clone(),
					original_language: item.original_language.clone(),
					since: state.since,
					searches: state.searches,
					// A fill-now is spent once the pass acted on it
					fill_now: state.fill_now && !matches!(next, Next::Grab(_)),
					next: words,
					offers: offer_rows(item, &offers, &meta, shows, aliases),
					episodes: item.episodes.clone(),
					updated_at: pass.now,
				},
			)
			.await
			.map_err(|error| error.to_string())?;
		}
		None => {
			store::clear_dead_end(pass.db, item.app.clone(), item.scope.clone())
				.await
				.map_err(|error| error.to_string())?;
		}
	}
	Ok(standing)
}

/// The profile advice: dead ends grouped by the cheapest set of rules that would unblock them.
fn advice_rows(standings: &[(String, String, Standing)], now: i64) -> Vec<AdviceRow> {
	let apps: BTreeSet<&str> = standings.iter().map(|(app, _, _)| app.as_str()).collect();
	let mut rows = Vec::new();
	for app in apps {
		let mine: Vec<(String, Standing)> = standings
			.iter()
			.filter(|(of, _, _)| of == app)
			.map(|(_, item, standing)| (item.clone(), standing.clone()))
			.collect();
		let releases: BTreeMap<&String, usize> = mine
			.iter()
			.filter_map(|(item, standing)| match standing {
				Standing::DeadEnd(dead_end) => Some((item, dead_end.releases)),
				_ => None,
			})
			.collect();
		for advice in advise(&mine) {
			rows.push(AdviceRow {
				app: app.to_owned(),
				rules: advice
					.rules
					.iter()
					.map(|rule| rule.as_str().to_owned())
					.collect(),
				items: i64::try_from(advice.items.len()).unwrap_or(i64::MAX),
				releases: i64::try_from(
					advice
						.items
						.iter()
						.filter_map(|item| releases.get(item))
						.sum::<usize>(),
				)
				.unwrap_or(i64::MAX),
				advice: advice
					.changes
					.iter()
					.map(|line| (*line).to_owned())
					.collect(),
				advised_at: now,
			});
		}
	}
	rows
}

/// One pass of the release playbooks.
pub(crate) async fn reconcile(pass: &Pass<'_>) -> Result<ReleaseOutcome, String> {
	let mut outcome = ReleaseOutcome::default();
	let read = pass.fleet.releases(ITEMS_PER_PASS, pass.deadline).await;
	let aliases = alias_table(pass, &read.shows).await?;
	let mut standings = Vec::new();
	for item in &read.items {
		if pass.gate.is_paused(&item.app) {
			continue;
		}
		let standing = item_pass(pass, item, &aliases, &read.shows, &mut outcome).await?;
		standings.push((item.app.clone(), item.scope.clone(), standing));
	}
	if !read.items.is_empty() {
		store::save_advice(pass.db, advice_rows(&standings, pass.now))
			.await
			.map_err(|error| error.to_string())?;
	}
	check_forced(pass, &mut outcome).await?;
	Ok(outcome)
}

/// Holds every open forced grab to the original audio of what it imported.
async fn check_forced(pass: &Pass<'_>, outcome: &mut ReleaseOutcome) -> Result<(), String> {
	let rows = store::forced_grabs(pass.db)
		.await
		.map_err(|error| error.to_string())?;
	for row in rows
		.into_iter()
		.filter(|row| row.state == "waiting" || row.state == "reopened")
	{
		let incident = format!("{FORCED_PREFIX}{}", row.action_id);
		let action_id = match row.action_id.strip_prefix(DECISION_PREFIX) {
			None => Some(row.action_id.clone()),
			// An approval whose run is not in the ledger yet, or that asked again, still waits
			Some(decision) => match follow(pass.actions, decision).await {
				Ok(Followed::Waiting(_)) | Err(_) => continue,
				Ok(Followed::Action(id)) => Some(id),
				Ok(Followed::Ended) => None,
			},
		};
		let status = match &action_id {
			Some(id) => match pass.actions.action(id).await {
				Ok(view) => view.status,
				Err(_) => continue,
			},
			// The owner answered without letting it run
			None => Status::Blocked,
		};
		match status {
			Status::Pending | Status::Executing => continue,
			Status::Shadow | Status::Failed | Status::Blocked | Status::Undone => {
				store::set_forced_state(
					pass.db,
					row.action_id.clone(),
					"dropped",
					Some("the grab never landed".to_owned()),
					pass.now,
					true,
				)
				.await
				.map_err(|error| error.to_string())?;
				incidents::resolve_incident(pass.db, &incident, pass.now)
					.await
					.map_err(|error| error.to_string())?;
				continue;
			}
			Status::Succeeded | Status::NeedsReverify => {}
		}
		let verdict = verify(pass, &row).await;
		let (state, reason, closed) = match verdict {
			Verdict::NotYet(reason) => (row.state.as_str(), reason, false),
			Verdict::Verified => ("verified", "the original audio is there".to_owned(), true),
			Verdict::Missing(reason) => ("reopened", reason, false),
		};
		let state: &'static str = match state {
			"verified" => "verified",
			"reopened" => "reopened",
			_ => "waiting",
		};
		store::set_forced_state(
			pass.db,
			row.action_id.clone(),
			state,
			Some(reason.clone()),
			pass.now,
			closed,
		)
		.await
		.map_err(|error| error.to_string())?;
		match state {
			"verified" => {
				outcome.verified += 1;
				incidents::resolve_incident(pass.db, &incident, pass.now)
					.await
					.map_err(|error| error.to_string())?;
			}
			"reopened" => {
				outcome.reopened += 1;
				incidents::open_incident(
					pass.db,
					&incident,
					Cause::UnverifiedFile.id(),
					"A forced grab imported files without the original audio",
					&reason,
					pass.now,
				)
				.await
				.map_err(|error| error.to_string())?;
			}
			_ => {}
		}
	}
	Ok(())
}

enum Verdict {
	/// Nothing to judge yet, or nothing to judge by.
	NotYet(String),
	Verified,
	/// The files do not show the original audio.
	Missing(String),
}

async fn verify(pass: &Pass<'_>, row: &ForcedGrabRow) -> Verdict {
	let Ok(write) = FleetWrite::from_params(&row.write) else {
		return Verdict::NotYet("the grab can't be read back".to_owned());
	};
	let files = match pass.fleet.imported(&write, pass.deadline).await {
		Ok(files) => files,
		Err(error) => return Verdict::NotYet(format!("its files could not be read: {error}")),
	};
	if files.is_empty() {
		return Verdict::NotYet("its files are not imported yet".to_owned());
	}
	let Some(original) = row.original_language.as_deref().and_then(language_code) else {
		return Verdict::NotYet(
			"the language it was made in is unknown, so no file can prove to have it".to_owned(),
		);
	};
	let requested: BTreeSet<EpisodeKey> = if row.episodes.is_empty() {
		files.iter().map(|file| key(file.owner)).collect()
	} else {
		row.episodes.iter().map(|id| key(*id)).collect()
	};
	let facts: Vec<FileFacts> = files
		.iter()
		.filter_map(|file| {
			file.info
				.as_ref()
				.map(|info| FileFacts::from_media_info(key(file.owner), info))
		})
		.collect();
	let found = check(
		Expectation {
			original,
			runtime_minutes: row.runtime_minutes,
			recycle_bin: false,
		},
		&requested,
		&facts,
	);
	if found.may_close() {
		return Verdict::Verified;
	}
	let problems: BTreeSet<String> = found
		.files
		.iter()
		.flat_map(|file| file.problems.iter().map(|problem| format!("{problem:?}")))
		.collect();
	Verdict::Missing(format!(
		"{} of {} file(s) lack audio in the language it was made in ({})",
		found
			.files
			.iter()
			.filter(|file| file.problems.iter().any(|problem| problem.blocks_closing()))
			.count(),
		requested.len(),
		problems.into_iter().collect::<Vec<_>>().join(", ")
	))
}

/// The grab a dead end's offer makes when the owner overrides the profile for it.
pub(crate) fn override_write(row: &DeadEndRow, guid: &str) -> Result<FleetWrite, String> {
	let offer = row
		.offers
		.iter()
		.find(|offer| offer.guid == guid)
		.ok_or_else(|| "the last search did not offer that release".to_owned())?;
	if let Some(why) = &offer.out_of_scope {
		return Err(format!("it can't be grabbed for this search: {why}"));
	}
	// The owner settles which series a release of a shared name is, with an alias, first
	if let Some(why) = &offer.collision {
		return Err(format!(
			"{why}: pick a release that names its year, with an alias that sets this series \
			 apart"
		));
	}
	let upstream = row
		.item
		.split_once('/')
		.map_or(row.item.as_str(), |(item, _)| item);
	let arr = if upstream.starts_with("series:") {
		crate::reconcile::write::Arr::Sonarr
	} else if upstream.starts_with("movie:") {
		crate::reconcile::write::Arr::Radarr
	} else {
		return Err("the item is neither a series nor a movie".to_owned());
	};
	Ok(FleetWrite::GrabRelease {
		arr,
		guid: offer.guid.clone(),
		indexer_id: offer.indexer_id,
		item: upstream.to_owned(),
		episodes: row.episodes.clone(),
		covers: offer.covers.clone(),
		title: offer.title.clone(),
	})
}

/// The params of a forced grab the page started, as the file check reads them back.
pub(crate) fn forced_row(
	row: &DeadEndRow,
	write: &FleetWrite,
	action_id: &str,
	original_language: Option<String>,
	now: i64,
) -> ForcedGrabRow {
	ForcedGrabRow {
		action_id: action_id.to_owned(),
		app: row.app.clone(),
		item: row.item.clone(),
		episodes: row.episodes.clone(),
		original_language,
		runtime_minutes: None,
		state: "waiting".to_owned(),
		reason: Some("its files are not imported yet".to_owned()),
		opened_at: now,
		checked_at: None,
		closed_at: None,
		write: write.params(),
	}
}
