//! The desired-state reconciler: the document loaded, the apps compared with it, and each
//! enforced difference proposed to the kernel as one action.
//!
//! What the document only recommends or escalates is kept for the Settings page and never
//! proposed. A setting declared `if_unset` is only proposed where the app has no value: the
//! evaluation leaves a value someone chose alone.

use std::path::Path;

use serde_json::{Value as Json, json};

use crate::desired::{
	DesiredState, Escalation, Remedy, Selector, Setting, Value, evaluate, sanitize_text,
};

use super::Pass;
use super::store::{self, DesiredRow, DriftRow};
use super::write::{FleetWrite, from_drift};

/// The desired state as loaded from its file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Loaded {
	/// Where it came from.
	pub source: Option<String>,
	/// The document, when it was read and valid.
	pub state: Option<DesiredState>,
	/// Why it was refused, in words that never quote the file.
	pub error: Option<String>,
}

impl Loaded {
	/// Reads the document at `path`; `None` when none is configured.
	pub(crate) fn read(path: Option<&Path>) -> Self {
		let Some(path) = path else {
			return Self::default();
		};
		let source = Some(path.display().to_string());
		match std::fs::read_to_string(path) {
			Err(error) => Self {
				source,
				state: None,
				error: Some(format!("the file could not be read: {}", error.kind())),
			},
			Ok(text) => match DesiredState::parse(&text) {
				Ok(state) => Self {
					source,
					state: Some(state),
					error: None,
				},
				Err(error) => Self {
					source,
					state: None,
					error: Some(sanitize_text(&error.to_string(), false)),
				},
			},
		}
	}
}

/// One declared rule as the Settings page lists it.
fn rule(scope: &str, key: &str, setting: &Setting) -> Json {
	json!({
		"scope": scope,
		"key": key,
		"want": sanitize_text(&setting.rule_value().to_string(), false),
		"enforce": setting.enforce.as_str().trim_matches('"'),
	})
}

/// What the document declares, as the Settings page lists it: every rule with its mode, the
/// interface rule, the managed profiles and the profile assertions.
pub(crate) fn assertions(state: &DesiredState) -> Json {
	let mut rules = Vec::new();
	for (arr, settings) in &state.seerr {
		for (key, setting) in settings {
			rules.push(rule(&format!("seerr ({arr})"), key, setting));
		}
	}
	let mut profiles = Vec::new();
	let mut membership = Vec::new();
	for (arr, policy) in &state.arrs {
		for (key, setting) in &policy.settings {
			rules.push(rule(arr.as_str(), key, setting));
		}
		for (key, setting) in &policy.indexer_settings {
			rules.push(rule(&format!("{arr} indexers"), key, setting));
		}
		if let Some(managed) = &policy.membership {
			membership.push(json!({
				"arr": arr.as_str(),
				"managed": managed.managed,
				"default": managed.default,
				"rehome": managed.rehome,
			}));
		}
		for assertion in &policy.assertions {
			profiles.push(json!({
				"arr": arr.as_str(),
				"profile": assertion.profile,
				"mustAllow": assertion.must_allow,
				"minScores": assertion.min_scores,
			}));
		}
	}
	for (selector, settings) in &state.libraries {
		for (key, setting) in settings {
			rules.push(rule(
				&format!("jellyfin library {}", label(selector)),
				key,
				setting,
			));
		}
	}
	for (selector, settings) in &state.users {
		for (key, setting) in settings {
			rules.push(rule(
				&format!("jellyfin user {}", label(selector)),
				key,
				setting,
			));
		}
	}
	let mut interface = Json::Null;
	if let Some(client) = &state.client {
		if let Some(binding) = client.interface() {
			interface = json!({ "want": binding.want.as_str(), "enforce": binding.enforce });
		}
		for (key, setting) in client.settings() {
			rules.push(rule("download client", key, setting));
		}
	}
	json!({
		"rules": rules,
		"interface": interface,
		"membership": membership,
		"profiles": profiles,
		"coverage": state.coverage.map(crate::desired::Coverage::as_str),
		"minEnabledIndexers": state.prowlarr.map(|prowlarr| prowlarr.min_enabled_indexers),
	})
}

fn label(selector: &Selector) -> String {
	match selector {
		Selector::All => "(all)".to_owned(),
		Selector::Named(name) => format!("{name:?}"),
	}
}

/// What one evaluation found and did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DesiredOutcome {
	pub findings: usize,
	pub proposed: Vec<String>,
}

pub(crate) async fn reconcile(pass: &Pass<'_>, loaded: &Loaded) -> Result<DesiredOutcome, String> {
	let row = DesiredRow {
		source: loaded.source.clone(),
		hash: loaded.state.as_ref().map(|state| state.hash().to_string()),
		assertions: loaded.state.as_ref().map_or(Json::Null, assertions),
		error: loaded.error.clone(),
		loaded_at: pass.now,
	};
	store::save_desired(pass.db, row)
		.await
		.map_err(|error| error.to_string())?;

	let Some(state) = &loaded.state else {
		store::save_drift(pass.db, Vec::new())
			.await
			.map_err(|error| error.to_string())?;
		return Ok(DesiredOutcome::default());
	};

	let live = pass.fleet.live(pass.deadline).await;
	let report = evaluate(state, &live.state);
	let names = pass.fleet.names();
	let mut outcome = DesiredOutcome {
		findings: report.findings.len(),
		proposed: Vec::new(),
	};
	let mut rows = Vec::new();

	for finding in &report.findings {
		let (remedy, detail) = match &finding.remedy {
			Remedy::Enforce(action) => ("enforce", format!("octarr sets it ({})", action.class)),
			Remedy::Recommend(_) => ("recommend", "report only: change it by hand".to_owned()),
			Remedy::Escalate(escalation) => ("escalate", escalated(escalation)),
		};
		let mut action_id = None;
		if let Remedy::Enforce(action) = &finding.remedy {
			for (spec, mut write) in from_drift(&action.write, &live.ids) {
				if let FleetWrite::UserPreference {
					user,
					key,
					if_unset,
					..
				} = &mut write
				{
					// Planned where the user had set nothing: one they set since is not overwritten
					*if_unset = live
						.state
						.jellyfin
						.as_ref()
						.and_then(|jellyfin| jellyfin.users.get(user.as_str()))
						.and_then(|fields| fields.get(key.as_str()))
						.is_none_or(Value::is_unset);
				}
				let paused = write
					.app(&names)
					.is_some_and(|app| pass.gate.is_paused(&app));
				if paused {
					continue;
				}
				let description = sanitize_text(&finding.diff(), false);
				if let Some(id) = pass.propose(spec, &write, description).await? {
					outcome.proposed.push(id.clone());
					action_id = Some(id);
				}
			}
		}
		rows.push(DriftRow {
			cause: finding.cause.id().to_owned(),
			subject: sanitize_text(&finding.subject.to_string(), false),
			key: finding.key.clone(),
			diff: sanitize_text(&finding.diff(), false),
			remedy: remedy.to_owned(),
			detail: sanitize_text(&detail, false),
			action_id,
			evaluated_at: pass.now,
		});
	}

	store::save_drift(pass.db, rows)
		.await
		.map_err(|error| error.to_string())?;
	Ok(outcome)
}

fn escalated(escalation: &Escalation) -> String {
	format!("only a person can: {escalation}")
}
