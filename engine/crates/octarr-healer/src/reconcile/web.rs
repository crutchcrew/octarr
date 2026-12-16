//! What the pages read of the reconcilers, and the one thing they ask of them: to put an outside
//! change back. That is proposed to the kernel like any other action, so its class, its mode and
//! its guards decide whether it runs.

use std::sync::{Arc, PoisonError};

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use octarr_core::actions::{ActionError, Proposal, Status};
use octarr_core::auth::Admin;
use octarr_core::db::DbError;
use octarr_core::log;
use octarr_core::service::{Context, json};
use serde::Serialize;
use serde_json::Value as Json;

use crate::desired::VpnInterface;

use super::Runtime;
use super::changes::{restore_write, status_of};
use super::fleet::Tunnel;
use super::follow::{Followed, follow};
use super::store::{self, ChangeRow, ContractRow, DriftRow, RuntimeIncident};
use super::tentacles::TentacleFleet;
use super::write::{CLIENT_ACTIVE_LIMIT, CLIENT_ALT_SPEEDS, CLIENT_SPEED_LIMITS, FleetWrite};
use crate::playbooks::releases::web::AskAnswer;

/// How many outside changes the log shows.
const CHANGES_SHOWN: u32 = 200;

/// How many incidents the runtime page shows.
const INCIDENTS_SHOWN: u32 = 100;

/// What `GET /api/v1/healer/desired` answers: the desired state as last loaded, and how the apps
/// differ from it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct DesiredView {
	/// Whether a document is configured.
	pub configured: bool,
	/// The document's hash, in full and short.
	pub hash: Option<String>,
	pub hash_short: Option<String>,
	/// What the document asserts, by area.
	#[cfg_attr(feature = "ts", ts(type = "unknown"))]
	pub assertions: Json,
	/// Why it could not be read, when it could not.
	pub error: Option<String>,
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub loaded_at: Option<i64>,
	pub drift: Vec<DriftRow>,
}

/// What `GET /api/v1/healer/runtime` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct RuntimeView {
	pub incidents: Vec<RuntimeIncident>,
	pub contracts: Vec<ContractRow>,
	/// The apps nothing is written to until their contract is as expected again.
	pub paused: Vec<String>,
}

/// What `GET /api/v1/healer/changes` answers.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct ChangesView {
	pub changes: Vec<ChangeRow>,
}

/// What a restore asked for came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct RestoreAnswer {
	/// How the kernel took it: `observed`, `waiting_for_owner`, `restored`, `blocked`, `refused`,
	/// `failed` and the like.
	pub status: String,
	pub action_id: Option<String>,
	pub message: Option<String>,
}

/// One download client as the panel shows it beside what octarr wants of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct ClientView {
	pub name: String,
	pub reachable: bool,
	pub listen_port: Option<u16>,
	pub interface: Option<String>,
	/// The one interface octarr ever binds a client to.
	pub desired_interface: String,
	/// The port the VPN forwards, which the client should listen on.
	pub forwarded_port: Option<u16>,
	/// Whether peers can reach the client: it is on the tunnel and listens on the forwarded port.
	pub connectable: Option<bool>,
	/// The playbooks the panel's controls propose.
	pub speed_limits_playbook: String,
	pub alt_speeds_playbook: String,
	pub active_limit_playbook: String,
}

/// What `GET /api/v1/healer/clients` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-runtime.ts"))]
pub struct ClientsView {
	/// Whether the VPN reconciler has read the clients since the engine started.
	pub read: bool,
	/// Whether the tunnel can be relied on.
	pub tunnel_up: Option<bool>,
	pub clients: Vec<ClientView>,
}

#[derive(Serialize)]
struct Problem {
	error: &'static str,
	message: String,
}

fn problem(status: StatusCode, error: &'static str, message: impl Into<String>) -> Response {
	json(
		status,
		&Problem {
			error,
			message: message.into(),
		},
	)
}

fn answered<T: Serialize>(result: Result<T, DbError>) -> Response {
	match result {
		Ok(answer) => json(StatusCode::OK, &answer),
		Err(error) => {
			log::warn(format_args!("healer: a page's read failed: {error}"));
			problem(
				StatusCode::SERVICE_UNAVAILABLE,
				"unavailable",
				"The healer's database did not answer.",
			)
		}
	}
}

async fn desired(context: &Context, runtime: &Runtime) -> Result<DesiredView, DbError> {
	let row = store::desired(context.db()).await?;
	let drift = store::drift(context.db()).await?;
	let short = |hash: &str| hash.chars().take(12).collect::<String>();
	Ok(match row {
		Some(row) => DesiredView {
			configured: runtime.desired_path.is_some(),
			hash_short: row.hash.as_deref().map(short),
			hash: row.hash,
			assertions: row.assertions,
			error: row.error,
			loaded_at: Some(row.loaded_at),
			drift,
		},
		None => DesiredView {
			configured: runtime.desired_path.is_some(),
			hash: None,
			hash_short: None,
			assertions: Json::Null,
			error: None,
			loaded_at: None,
			drift,
		},
	})
}

async fn runtime_view(context: &Context, runtime: &Runtime) -> Result<RuntimeView, DbError> {
	Ok(RuntimeView {
		incidents: store::incidents(context.db(), INCIDENTS_SHOWN).await?,
		contracts: store::contracts(context.db()).await?,
		paused: runtime.gate.paused().into_iter().collect(),
	})
}

fn clients(runtime: &Runtime) -> ClientsView {
	let read = runtime
		.last_vpn
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.clone();
	let Some(read) = read else {
		return ClientsView {
			read: false,
			tunnel_up: None,
			clients: Vec::new(),
		};
	};
	let (tunnel_up, forwarded_port) = match &read.tunnel {
		Tunnel::Absent => (None, None),
		Tunnel::Unreachable(_) => (Some(false), None),
		Tunnel::Up {
			running,
			unknown_status,
			forwarded_port,
		} => (Some(*running && unknown_status.is_none()), *forwarded_port),
	};
	ClientsView {
		read: true,
		tunnel_up,
		clients: read
			.clients
			.into_iter()
			.map(|client| {
				let tunnelled = client
					.interface
					.as_deref()
					.is_some_and(VpnInterface::is_vpn_name);
				ClientView {
					connectable: client
						.reachable
						.then(|| {
							forwarded_port.map(|port| tunnelled && client.listen_port == Some(port))
						})
						.flatten(),
					name: client.name,
					reachable: client.reachable,
					listen_port: client.listen_port,
					interface: client.interface,
					desired_interface: VpnInterface::TUN0.to_string(),
					forwarded_port,
					speed_limits_playbook: CLIENT_SPEED_LIMITS.name.to_owned(),
					alt_speeds_playbook: CLIENT_ALT_SPEEDS.name.to_owned(),
					active_limit_playbook: CLIENT_ACTIVE_LIMIT.name.to_owned(),
				}
			})
			.collect(),
	}
}

/// Whether a restore that came to `status` may be asked for again.
fn retryable(status: &str) -> bool {
	matches!(
		status,
		"failed" | "refused" | "blocked" | "observed" | "declined" | "undone"
	)
}

/// How a restore action stands, in the words the change log keeps.
const fn action_status(status: Status) -> &'static str {
	match status {
		Status::Shadow => "observed",
		Status::Pending | Status::Executing | Status::NeedsReverify => "in_progress",
		Status::Succeeded => "restored",
		Status::Failed => "failed",
		Status::Blocked => "blocked",
		Status::Undone => "undone",
	}
}

/// What became of the restore `action` names since it was asked for: the owner's answer to its
/// decision, and the action that answer led to. `None` while nothing settled it.
async fn followed(
	context: &Context,
	status: &str,
	action: &str,
) -> Result<Option<(Option<String>, &'static str)>, ActionError> {
	if status == "waiting_for_owner" {
		return Ok(match follow(context.actions(), action).await? {
			// Still with the owner, or approved and not run yet: it stays asked for. A decision
			// that asked again is waited on in its stead
			Followed::Waiting(decision) => {
				(decision != action).then_some((Some(decision), "waiting_for_owner"))
			}
			// Turned down, or let lapse: nothing was sent
			Followed::Ended => Some((Some(action.to_owned()), "declined")),
			Followed::Action(action_id) => {
				let view = context.actions().action(&action_id).await?;
				Some((Some(action_id), action_status(view.status)))
			}
		});
	}
	if matches!(
		status,
		"in_progress" | "unverified" | "already_done" | "restored"
	) {
		let view = context.actions().action(action).await?;
		return Ok(Some((Some(action.to_owned()), action_status(view.status))));
	}
	Ok(None)
}

/// The change as it stands now: a restore that waited for the owner, or was on its way, read
/// again from the kernel and kept as it settled.
async fn settle(context: &Context, mut row: ChangeRow) -> ChangeRow {
	let (Some(status), Some(action)) = (row.restore_status.clone(), row.restore_action.clone())
	else {
		return row;
	};
	match followed(context, &status, &action).await {
		Ok(Some((action, now))) if now != status || action != row.restore_action => {
			// Kept only while the row still names what was read: a newer restore asked for in
			// the meantime is never overwritten by this one's settling
			match store::settle_restore(
				context.db(),
				row.id,
				row.restore_action.clone(),
				action.clone(),
				now.to_owned(),
			)
			.await
			{
				Ok(true) => {
					row.restore_action = action;
					row.restore_status = Some(now.to_owned());
				}
				// Another ask moved it on first: what the row holds now is what stands
				Ok(false) => {
					if let Ok(Some(current)) = store::change(context.db(), row.id).await {
						return current;
					}
				}
				Err(error) => {
					log::warn(format_args!(
						"healer: a restore's state was not kept: {error}"
					));
				}
			}
		}
		Ok(_) => {}
		Err(error) => {
			log::warn(format_args!(
				"healer: a restore could not be followed: {error}"
			));
		}
	}
	row
}

/// Proposes the restore the change `id` offers. The kernel decides the rest: the restore
/// playbooks are A3, so they wait for the owner's decision unless the owner set them otherwise.
async fn restore(context: &Context, runtime: &Runtime, id: i64) -> Response {
	let row = match store::change(context.db(), id).await {
		Ok(Some(row)) => settle(context, row).await,
		Ok(None) => return problem(StatusCode::NOT_FOUND, "not_found", "No such change."),
		Err(error) => return answered::<()>(Err(error)),
	};
	// One that is on its way, or done, is not asked for twice; one that failed or was turned
	// down may be
	if row
		.restore_status
		.as_deref()
		.is_some_and(|status| !retryable(status))
	{
		return problem(
			StatusCode::CONFLICT,
			"already_asked",
			"A restore of this change was already asked for.",
		);
	}
	let fleet = runtime.slot.get().unwrap_or_else(|| {
		Arc::new(TentacleFleet::new(
			context.apps(),
			runtime.webhook_url.clone(),
			Arc::clone(&runtime.created),
		))
	});
	let (spec, write) = match restore_write(&row, &fleet.names()) {
		Ok(planned) => planned,
		Err(reason) => return problem(StatusCode::UNPROCESSABLE_ENTITY, "not_offered", reason),
	};
	let description = format!(
		"Put back the {} {} in {}, changed outside octarr",
		row.object_kind.replace('_', " "),
		row.object_id,
		row.app
	);
	let proposal = Proposal::new(spec.name, write.target(), description).params(write.params());
	let outcome = match context.actions().propose(proposal).await {
		Ok(outcome) => outcome,
		Err(error) => {
			return problem(
				StatusCode::UNPROCESSABLE_ENTITY,
				"refused",
				error.to_string(),
			);
		}
	};
	let status = status_of(outcome.result).to_owned();
	let asked = outcome
		.action_id
		.clone()
		.or_else(|| outcome.decision_id.clone());
	if let Err(error) = store::set_restore(context.db(), id, asked, status.clone()).await {
		return answered::<()>(Err(error));
	}
	context.publish([super::TOPIC]);
	json(
		StatusCode::OK,
		&RestoreAnswer {
			status,
			action_id: outcome.action_id,
			message: outcome.message,
		},
	)
}

/// A control of the client panel.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, tag = "control")]
enum ClientAsk {
	/// Bytes per second; `None` or zero for no limit.
	SpeedLimits {
		download: Option<u64>,
		upload: Option<u64>,
	},
	AltSpeeds {
		on: bool,
	},
	ActiveLimit {
		max: u32,
	},
}

/// Proposes one control of the client panel to the kernel, as an action of its playbook.
async fn client_control(
	context: &Context,
	runtime: &Runtime,
	client: String,
	body: &[u8],
) -> Response {
	let Ok(ask) = serde_json::from_slice::<ClientAsk>(body) else {
		return problem(
			StatusCode::BAD_REQUEST,
			"invalid",
			"The request's JSON doesn't fit.",
		);
	};
	let fleet = runtime.slot.get().unwrap_or_else(|| {
		Arc::new(TentacleFleet::new(
			context.apps(),
			runtime.webhook_url.clone(),
			Arc::clone(&runtime.created),
		))
	});
	if !fleet.names().clients.contains(&client) {
		return problem(
			StatusCode::NOT_FOUND,
			"not_found",
			"No such download client.",
		);
	}
	let none_if_zero = |limit: Option<u64>| limit.filter(|limit| *limit > 0);
	let (spec, write, description) = match ask {
		ClientAsk::SpeedLimits { download, upload } => (
			CLIENT_SPEED_LIMITS,
			FleetWrite::SpeedLimits {
				client: client.clone(),
				download: none_if_zero(download),
				upload: none_if_zero(upload),
			},
			format!("Set {client}'s speed limits"),
		),
		ClientAsk::AltSpeeds { on } => (
			CLIENT_ALT_SPEEDS,
			FleetWrite::AltSpeeds {
				client: client.clone(),
				on,
			},
			format!(
				"Turn {client}'s alternative speed limits {}",
				if on { "on" } else { "off" }
			),
		),
		ClientAsk::ActiveLimit { max } => (
			CLIENT_ACTIVE_LIMIT,
			FleetWrite::ClientPreferences {
				client: client.clone(),
				bind_tunnel: false,
				listen_port: None,
				max_active_downloads: Some(max),
				dont_count_slow_torrents: None,
				excluded_file_names: None,
			},
			format!("Let {client} run {max} download(s) at once"),
		),
	};
	let proposal = Proposal::new(spec.name, write.target(), description).params(write.params());
	match context.actions().propose(proposal).await {
		Ok(outcome) => {
			context.publish([super::TOPIC]);
			json(
				StatusCode::OK,
				&RestoreAnswer {
					status: status_of(outcome.result).to_owned(),
					action_id: outcome.action_id.or(outcome.decision_id),
					message: outcome.message,
				},
			)
		}
		Err(error) => problem(
			StatusCode::UNPROCESSABLE_ENTITY,
			"refused",
			error.to_string(),
		),
	}
}

/// The reconcilers' routes under `/api/v1/healer`.
pub(crate) fn routes(context: &Context, runtime: &Arc<Runtime>) -> Router {
	let with = |context: &Context| (context.clone(), Arc::clone(runtime));
	let desired_at = with(context);
	let runtime_at = with(context);
	let changes_at = with(context);
	let restore_at = with(context);
	let clients_at = Arc::clone(runtime);
	let control_at = with(context);
	let check_at = context.clone();

	Router::new()
		.route(
			"/desired",
			get(move || {
				let (context, runtime) = desired_at.clone();
				async move { answered(desired(&context, &runtime).await) }
			}),
		)
		.route(
			"/runtime",
			get(move || {
				let (context, runtime) = runtime_at.clone();
				async move { answered(runtime_view(&context, &runtime).await) }
			}),
		)
		.route(
			"/changes",
			get(move || {
				let (context, _) = changes_at.clone();
				async move {
					let changes = match store::changes(context.db(), CHANGES_SHOWN).await {
						Ok(changes) => changes,
						Err(error) => return answered::<ChangesView>(Err(error)),
					};
					let mut settled = Vec::with_capacity(changes.len());
					for row in changes {
						settled.push(settle(&context, row).await);
					}
					answered(Ok(ChangesView { changes: settled }))
				}
			}),
		)
		.route(
			"/changes/{id}/restore",
			post(move |_: Admin, Path(id): Path<i64>| {
				let (context, runtime) = restore_at.clone();
				async move { restore(&context, &runtime, id).await }
			}),
		)
		.route(
			"/clients",
			get(move || {
				let runtime = Arc::clone(&clients_at);
				async move { json(StatusCode::OK, &clients(&runtime)) }
			}),
		)
		.route(
			"/clients/{client}/control",
			post(
				move |_: Admin, Path(client): Path<String>, body: axum::body::Bytes| {
					let (context, runtime) = control_at.clone();
					async move { client_control(&context, &runtime, client, &body).await }
				},
			),
		)
		.route(
			"/runtime/check",
			post(move |_: Admin| {
				let context = check_at.clone();
				async move { check_now(&context) }
			}),
		)
		.merge(crate::playbooks::releases::web::routes(context))
}

/// Asks for a runtime pass now rather than at its next turn.
fn check_now(context: &Context) -> Response {
	// A pass already running, or a paused service, means the asked-for pass is the next one
	let message = match context.jobs().trigger(super::RUNTIME_JOB) {
		Ok(_) => "A check of the apps started.",
		Err(_) => "A check is already running; its result shows when it ends.",
	};
	json(
		StatusCode::ACCEPTED,
		&AskAnswer {
			ok: true,
			message: message.to_owned(),
			action_id: None,
		},
	)
}
