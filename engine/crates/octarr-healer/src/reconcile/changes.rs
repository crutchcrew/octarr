//! The outside-changes log: each pass reads the watched objects, compares them with the last
//! read, sets aside what octarr wrote itself, and keeps the rest with a restore offer.
//!
//! Everything kept or shown here went through the desired-state module's masking: the snapshots,
//! the changed fields and the offers. A restore is proposed to the kernel as an A3 action, so it
//! waits for the owner, and it is built only from values known in full. No offer and no restore
//! ever names an interface: a client's preferences are put back through a write that has no
//! field for one.

use serde_json::{Map, Value as Json};

use octarr_core::actions::OutcomeKind;

use crate::desired::{
	FieldOp, FieldWrite, Node, ObjectKey, ObjectKind, OutsideChange, OwnChange, OwnWrite, Restore,
	Unavailable, WriteOutcome, compare, keys,
};
use crate::diagnose::REDACTED;

use super::Pass;
use super::nodes::{json_of, node_of};
use super::store::{self, ChangeRow, FieldRow, RestoreRow};
use super::write::{
	AppNames, Arr, FleetWrite, MEDIA_MANAGEMENT, PlaybookSpec, RESTORE_CLIENT, RESTORE_CONFIG,
	RESTORE_INDEXER, RESTORE_INDEXER_FIELDS,
};

/// How many of its own landed actions the healer sets aside when it compares two reads.
const OWN_WRITES_READ: u32 = 500;

/// What one comparison found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ChangesOutcome {
	/// Whether there was an earlier read to compare with.
	pub compared: bool,
	pub changes: usize,
	pub urgent: usize,
}

pub(crate) async fn reconcile(pass: &Pass<'_>) -> Result<ChangesOutcome, String> {
	for key in pass.fleet.created() {
		store::add_own_created(pass.db, key, pass.now)
			.await
			.map_err(|error| error.to_string())?;
	}
	let revision = u64::try_from(pass.now).unwrap_or(0);
	let read = pass.fleet.watched(revision, pass.deadline).await;
	let before = store::load_snapshot(pass.db)
		.await
		.map_err(|error| error.to_string())?;
	let mut outcome = ChangesOutcome::default();

	if let Some(before) = before {
		let ledger = own_writes(pass).await?;
		let found = compare(&before, &read.snapshot, &ledger);
		outcome.compared = true;
		outcome.changes = found.len();
		outcome.urgent = found.iter().filter(|change| change.urgent).count();
		let names = pass.fleet.names();
		let rows: Vec<ChangeRow> = found
			.iter()
			.map(|change| row(change, &names, pass.now))
			.collect();
		store::insert_changes(pass.db, rows)
			.await
			.map_err(|error| error.to_string())?;
		if outcome.urgent > 0 {
			octarr_core::log::warn(format_args!(
				"healer: {} urgent change(s) made outside octarr: an enabled indexer was \
				 deleted or switched off",
				outcome.urgent
			));
		}
	}

	store::save_snapshot(pass.db, &read.snapshot, &read.whole, read.reads)
		.await
		.map_err(|error| error.to_string())?;
	Ok(outcome)
}

/// What the ledger says the healer wrote to the watched objects, and what it created.
async fn own_writes(pass: &Pass<'_>) -> Result<Vec<OwnWrite>, String> {
	let names = pass.fleet.names();
	let mut writes = Vec::new();
	for view in pass
		.actions
		.ledger(
			pass.actions.service(),
			Some(octarr_core::actions::Status::Succeeded),
			OWN_WRITES_READ,
		)
		.await
		.map_err(|error| error.to_string())?
	{
		let Ok(write) = FleetWrite::from_params(&view.params) else {
			continue;
		};
		let Some(key) = write.object(&names) else {
			continue;
		};
		let at = view.completed_at.unwrap_or(view.updated_at);
		writes.push(OwnWrite {
			key,
			revision: u64::try_from(at).unwrap_or(0),
			outcome: WriteOutcome::Succeeded,
			change: OwnChange::Updated(fields_of(&write)),
		});
	}
	for (key, revision) in store::own_created(pass.db)
		.await
		.map_err(|error| error.to_string())?
	{
		writes.push(OwnWrite {
			key,
			revision: u64::try_from(revision).unwrap_or(0),
			outcome: WriteOutcome::Succeeded,
			change: OwnChange::Created,
		});
	}
	Ok(writes)
}

fn set(path: &str, value: Node) -> FieldWrite {
	FieldWrite {
		path: path.to_owned(),
		op: FieldOp::Set(value),
	}
}

/// The fields of a watched object a write sets, by the path the comparison spells them with.
fn fields_of(write: &FleetWrite) -> Vec<FieldWrite> {
	match write {
		FleetWrite::ClientPreferences {
			bind_tunnel,
			listen_port,
			max_active_downloads,
			dont_count_slow_torrents,
			excluded_file_names,
			..
		} => {
			let mut fields = Vec::new();
			if *bind_tunnel {
				fields.push(set(
					keys::NETWORK_INTERFACE,
					Node::Text(octarr_tentacles::qbittorrent::TUNNEL_INTERFACE.to_owned()),
				));
			}
			if let Some(port) = listen_port {
				fields.push(set("listen_port", Node::Int(i64::from(*port))));
			}
			if let Some(limit) = max_active_downloads {
				fields.push(set(
					keys::MAX_ACTIVE_DOWNLOADS,
					Node::Int(i64::from(*limit)),
				));
			}
			if let Some(dont) = dont_count_slow_torrents {
				fields.push(set(keys::DONT_COUNT_SLOW_TORRENTS, Node::Bool(*dont)));
			}
			if let Some(patterns) = excluded_file_names {
				fields.push(set(keys::EXCLUDED_FILE_NAMES, Node::Text(patterns.clone())));
				fields.push(set(
					"excluded_file_names_enabled",
					Node::Bool(!patterns.is_empty()),
				));
			}
			fields
		}
		FleetWrite::SpeedLimits {
			download, upload, ..
		} => vec![
			set(
				"dl_limit",
				Node::Int(download.and_then(|v| i64::try_from(v).ok()).unwrap_or(0)),
			),
			set(
				"up_limit",
				Node::Int(upload.and_then(|v| i64::try_from(v).ok()).unwrap_or(0)),
			),
		],
		FleetWrite::ArrSetting { key, value, .. } => {
			config_field(key).map_or_default(|field| vec![set(field, node_of(value))])
		}
		FleetWrite::ConfigFields { fields, .. } | FleetWrite::IndexerFields { fields, .. } => {
			fields
				.iter()
				.map(|(path, value)| set(path, node_of(value)))
				.collect()
		}
		FleetWrite::IndexerSetting { key, value, .. } if key == keys::INDEXER_FAIL_DOWNLOADS => {
			vec![set("fields[name=failDownloads].value", node_of(value))]
		}
		_ => Vec::new(),
	}
}

/// The field of the arrs' config a normalized setting is kept in.
pub(crate) fn config_field(key: &str) -> Option<&'static str> {
	match key {
		keys::RECYCLE_BIN => Some("recycleBin"),
		keys::RECYCLE_BIN_CLEANUP_DAYS => Some("recycleBinCleanupDays"),
		keys::PROPERS_AND_REPACKS => Some("downloadPropersAndRepacks"),
		keys::COMPLETED_DOWNLOAD_HANDLING => Some("enableCompletedDownloadHandling"),
		_ => None,
	}
}

/// The client preferences a restore may put back, each by its key. An interface key is never
/// one of them.
const CLIENT_RESTORABLE: [&str; 4] = [
	"listen_port",
	keys::MAX_ACTIVE_DOWNLOADS,
	keys::DONT_COUNT_SLOW_TORRENTS,
	keys::EXCLUDED_FILE_NAMES,
];

fn row(change: &OutsideChange, names: &AppNames, now: i64) -> ChangeRow {
	let restore = restore_row(change, names);
	ChangeRow {
		id: 0,
		app: change.key.app.clone(),
		object_kind: change.key.kind.as_str().to_owned(),
		object_id: change.key.id.clone(),
		change: change.kind.as_str().to_owned(),
		before: change.before.as_ref().map(|object| json_of(object.node())),
		after: change.after.as_ref().map(|object| json_of(object.node())),
		fields: change
			.fields
			.iter()
			.map(|field| FieldRow {
				path: field.path.clone(),
				before: field.before.as_ref().map(json_of),
				after: field.after.as_ref().map(json_of),
			})
			.collect(),
		restore,
		urgent: change.urgent,
		detected_at: now,
		restore_action: None,
		restore_status: None,
	}
}

fn restore_row(change: &OutsideChange, names: &AppNames) -> RestoreRow {
	let arr = arr_of(&change.key.app, names);
	match &change.restore {
		Restore::Recreate { payload, reenter } => RestoreRow {
			kind: "recreate".to_owned(),
			payload: Some(json_of(payload)),
			reenter: reenter.clone(),
			reason: None,
			offered: change.key.kind == ObjectKind::Indexer && arr.is_some(),
		},
		Restore::Revert {
			fields,
			reenter,
			credential_added,
		} => {
			let mut payload = Map::new();
			for (path, value) in fields {
				payload.insert(path.clone(), value.as_ref().map_or(Json::Null, json_of));
			}
			let mut reenter = reenter.clone();
			reenter.extend(credential_added.iter().cloned());
			let offered = !payload.is_empty()
				&& match change.key.kind {
					ObjectKind::ClientPreferences => payload
						.keys()
						.all(|path| CLIENT_RESTORABLE.contains(&path.as_str())),
					ObjectKind::Indexer | ObjectKind::MediaManagement => arr.is_some(),
					_ => false,
				};
			RestoreRow {
				kind: "revert".to_owned(),
				payload: Some(Json::Object(payload)),
				reenter,
				reason: (!offered).then(|| {
					"octarr can't put this back itself; the values are shown to do it by hand"
						.to_owned()
				}),
				offered,
			}
		}
		Restore::Remove => RestoreRow {
			kind: "remove".to_owned(),
			payload: None,
			reenter: Vec::new(),
			reason: Some("octarr never deletes what someone added; remove it by hand".to_owned()),
			offered: false,
		},
		Restore::Unavailable(why) => RestoreRow {
			kind: "unavailable".to_owned(),
			payload: None,
			reenter: Vec::new(),
			reason: Some(
				match why {
					Unavailable::Singleton => "the object exists once and can only be changed",
					Unavailable::PartialRead => {
						"the app returned only part of it, so it can't be rebuilt"
					}
					Unavailable::Withheld => "octarr never puts this back",
				}
				.to_owned(),
			),
			offered: false,
		},
	}
}

fn arr_of(app: &str, names: &AppNames) -> Option<Arr> {
	if names.sonarr.as_deref() == Some(app) {
		Some(Arr::Sonarr)
	} else if names.radarr.as_deref() == Some(app) {
		Some(Arr::Radarr)
	} else {
		None
	}
}

/// Whether a JSON value still holds a mask anywhere.
pub(crate) fn holds_mask(value: &Json) -> bool {
	match value {
		Json::String(text) => text == REDACTED,
		Json::Array(items) => items.iter().any(holds_mask),
		Json::Object(fields) => fields.values().any(holds_mask),
		_ => false,
	}
}

/// The write that carries out a change's restore offer, and the playbook that proposes it.
pub(crate) fn restore_write(
	row: &ChangeRow,
	names: &AppNames,
) -> Result<(PlaybookSpec, FleetWrite), String> {
	if !row.restore.offered {
		return Err(row
			.restore
			.reason
			.clone()
			.unwrap_or_else(|| "nothing can be offered".to_owned()));
	}
	let payload = row.restore.payload.clone().unwrap_or(Json::Null);
	// A masked value is never written back: it would replace the credential with the mask
	if holds_mask(&payload) {
		return Err("the offer holds a masked value, which only a person can enter".to_owned());
	}
	let fields = || match &payload {
		Json::Object(fields) => fields.clone(),
		_ => Map::new(),
	};
	let arr = || arr_of(&row.app, names).ok_or_else(|| "no such media manager".to_owned());
	let kind = super::store::kind_named(&row.object_kind);
	match (kind, row.restore.kind.as_str()) {
		(Some(ObjectKind::Indexer), "recreate") => Ok((
			RESTORE_INDEXER,
			FleetWrite::RecreateIndexer {
				arr: arr()?,
				payload,
			},
		)),
		(Some(ObjectKind::Indexer), "revert") => Ok((
			RESTORE_INDEXER_FIELDS,
			FleetWrite::IndexerFields {
				arr: arr()?,
				id: row
					.object_id
					.parse()
					.map_err(|_| "the indexer's id is not a number".to_owned())?,
				fields: fields(),
			},
		)),
		(Some(ObjectKind::MediaManagement), "revert") => Ok((
			RESTORE_CONFIG,
			FleetWrite::ConfigFields {
				arr: arr()?,
				section: MEDIA_MANAGEMENT.to_owned(),
				fields: fields(),
			},
		)),
		(Some(ObjectKind::ClientPreferences), "revert") => {
			let fields = fields();
			let int = |key: &str| fields.get(key).and_then(Json::as_i64);
			// Only the preferences a restore may put back are read: an interface key, were one
			// there, has nowhere to go
			let write = FleetWrite::ClientPreferences {
				client: row.app.clone(),
				bind_tunnel: false,
				listen_port: int("listen_port").and_then(|port| u16::try_from(port).ok()),
				max_active_downloads: int(keys::MAX_ACTIVE_DOWNLOADS)
					.and_then(|limit| u32::try_from(limit).ok()),
				dont_count_slow_torrents: fields
					.get(keys::DONT_COUNT_SLOW_TORRENTS)
					.and_then(Json::as_bool),
				excluded_file_names: fields
					.get(keys::EXCLUDED_FILE_NAMES)
					.and_then(Json::as_str)
					.map(str::to_owned),
			};
			Ok((RESTORE_CLIENT, write))
		}
		_ => Err("octarr can't put this kind of change back".to_owned()),
	}
}

/// What a proposal's outcome is called on the outside-changes log.
pub(crate) const fn status_of(kind: OutcomeKind) -> &'static str {
	match kind {
		OutcomeKind::Shadow => "observed",
		OutcomeKind::Blocked => "blocked",
		OutcomeKind::NeedsDecision => "waiting_for_owner",
		OutcomeKind::AlreadyDone => "already_done",
		OutcomeKind::Succeeded => "restored",
		OutcomeKind::Failed => "failed",
		OutcomeKind::Unverified => "unverified",
		OutcomeKind::Escalated => "escalated",
		OutcomeKind::Refused => "refused",
	}
}

/// The key an object the healer recreated is watched under.
pub(crate) fn created_key(app: &str, id: i64) -> ObjectKey {
	ObjectKey::new(app, ObjectKind::Indexer, id.to_string())
}
