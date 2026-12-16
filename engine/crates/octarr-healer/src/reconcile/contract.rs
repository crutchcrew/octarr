//! Contract drift and service health.
//!
//! Each pass reads every app's version. An app whose answers hold a value octarr does not know,
//! such as a renamed state, or whose version is outside what its tentacle was written for, gets
//! one incident, and every playbook that writes to it is paused: the handlers refuse, and the
//! reconcilers propose nothing for it. Nothing is ever done on an unknown value. The pause lifts
//! on the first check that finds the app as expected again.
//!
//! Health is what the apps report about themselves and what their answers show: an indexer
//! failing, the challenge proxy failing, a health check, a key that is no longer accepted. One
//! incident per app and cause, resolved when it is no longer seen.

use std::collections::{BTreeMap, BTreeSet};

use crate::cause::Cause;

use super::Pass;
use super::store::{self, ContractRow};

/// The incidents of contract drift are kept under this prefix, with the app's name after it.
pub(crate) const CONTRACT_PREFIX: &str = "contract:";

/// The incidents of health are kept under this prefix.
pub(crate) const HEALTH_PREFIX: &str = "health:";

/// What the probe did in one pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ContractOutcome {
	/// The apps whose playbooks are paused.
	pub paused: BTreeSet<String>,
	/// The apps whose version changed since the last check.
	pub changed: BTreeSet<String>,
}

pub(crate) async fn reconcile(pass: &Pass<'_>) -> Result<ContractOutcome, String> {
	let reads = pass.fleet.contracts(pass.deadline).await;
	let before: BTreeMap<String, ContractRow> = store::contracts(pass.db)
		.await
		.map_err(|error| error.to_string())?
		.into_iter()
		.map(|row| (row.app.clone(), row))
		.collect();
	let mut outcome = ContractOutcome::default();

	// An app that did not answer keeps what its last check found
	for (app, row) in &before {
		let answered = reads
			.iter()
			.any(|read| &read.app == app && read.version.is_some());
		if !answered && row.status == "drift" {
			outcome.paused.insert(app.clone());
		}
	}

	for read in reads {
		let Some(version) = read.version.clone() else {
			continue;
		};
		let mut lines = read.drift.clone();
		lines.extend(
			read.unknown
				.iter()
				.map(|value| format!("an unknown value {value:?}")),
		);
		let key = format!("{CONTRACT_PREFIX}{}", read.app);
		let previous = before.get(&read.app);
		if previous.is_some_and(|row| row.version != version) {
			outcome.changed.insert(read.app.clone());
		}
		if lines.is_empty() {
			store::resolve_incident(pass.db, &key, pass.now)
				.await
				.map_err(|error| error.to_string())?;
		} else {
			let since = previous
				.filter(|row| row.version != version)
				.map_or_default(|row| format!(" It was {} before.", row.version));
			let detail = format!(
				"{} {version} answers otherwise than octarr expects: {}.{since} Every playbook that \
				 writes to it is paused until it answers as expected again.",
				read.app,
				lines.join("; ")
			);
			store::open_incident(
				pass.db,
				&key,
				Cause::AppVersionChanged.id(),
				&format!("{} changed under octarr", read.app),
				&detail,
				pass.now,
			)
			.await
			.map_err(|error| error.to_string())?;
			outcome.paused.insert(read.app.clone());
		}
		store::save_contract(
			pass.db,
			ContractRow {
				app: read.app.clone(),
				kind: read.kind.clone(),
				version,
				status: if lines.is_empty() { "ok" } else { "drift" }.to_owned(),
				drift: lines,
				checked_at: pass.now,
			},
		)
		.await
		.map_err(|error| error.to_string())?;
	}

	pass.gate.set(outcome.paused.clone());
	Ok(outcome)
}

/// Opens an incident per app and cause the apps' health shows, and resolves the rest.
pub(crate) async fn health(pass: &Pass<'_>) -> Result<usize, String> {
	let reads = pass.fleet.health(pass.deadline).await;
	let mut keep = Vec::new();
	for read in reads {
		let mut by_cause: BTreeMap<Cause, Vec<String>> = BTreeMap::new();
		for (cause, line) in read.problems {
			by_cause.entry(cause).or_default().push(line);
		}
		for (cause, lines) in by_cause {
			let key = format!("{HEALTH_PREFIX}{}:{}", read.app, cause.id());
			store::open_incident(
				pass.db,
				&key,
				cause.id(),
				&format!("{}: {}", read.app, cause.description()),
				&lines.join("; "),
				pass.now,
			)
			.await
			.map_err(|error| error.to_string())?;
			keep.push(key);
		}
	}
	let open = keep.len();
	store::resolve_others(pass.db, HEALTH_PREFIX, keep, pass.now)
		.await
		.map_err(|error| error.to_string())?;
	Ok(open)
}
