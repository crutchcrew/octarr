//! The downloads list as a service of the head: what it needs, its table, its routes, its job,
//! its page and what it says on Home. It reads every download client through the one
//! [`DownloadClient`](octarr_tentacles::download::DownloadClient) trait, so a new client needs
//! nothing here. No route or job of it changes anything in a client: a change is a playbook of
//! [`crate::actions`], proposed to the action kernel. What another service says about a transfer
//! comes from the head's shared verdicts, never from that service's tables.

#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Request};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use octarr_core::apps::Kind;
use octarr_core::auth::{RequireScope, scope};
use octarr_core::db::rusqlite::OptionalExtension as _;
use octarr_core::db::{DbError, MigrationSet, ServiceDatabase};
use octarr_core::jobs::{Job, JobError};
use octarr_core::metrics::Counter;
use octarr_core::service::{
	BoxFuture, Context, MountError, NavEntry, Needs, Service, Summary, SummaryError, SummaryStatus,
	json,
};
use octarr_tentacles::Instant;
use serde::Serialize;

use crate::actions::{self, Staged};
use crate::model::{self, ClientHealth, DownloadState, ListQuery, RawQuery, TransferAnswer};
use crate::poll::{Missing, POLL_DEADLINE, Poller, TICK, transfer_topic};

/// The service's id: its routes, its tables, its topics and what a page watches.
pub const ID: &str = "downloads";

/// The kinds of app the service reads: the download clients.
pub const KINDS: [Kind; 2] = [Kind::QBittorrent, Kind::Transmission];

/// How often the heartbeat job runs.
const HEARTBEAT_EVERY: Duration = Duration::from_mins(5);

const MIGRATIONS: MigrationSet = MigrationSet::new(
	ID,
	&[octarr_core::migration!("migrations/0001_heartbeat.sql")],
);

/// The downloads service.
#[derive(Clone)]
pub struct Downloads {
	tick: Duration,
	/// Set as the routes are, at boot: the summary shares its looks.
	poller: Arc<OnceLock<Arc<Poller>>>,
	/// Torrent files sent ahead of the action that adds them.
	staged: Staged,
	/// Set once the playbooks are registered with the kernel.
	registered: Arc<OnceLock<()>>,
}

impl Default for Downloads {
	fn default() -> Self {
		Self::polling_every(TICK)
	}
}

impl Downloads {
	/// The service, whose loop wakes every `tick` while a page watches.
	#[must_use]
	pub fn polling_every(tick: Duration) -> Self {
		Self {
			tick,
			poller: Arc::default(),
			staged: Staged::default(),
			registered: Arc::default(),
		}
	}

	/// The torrent files that wait for the action that adds them.
	#[must_use]
	pub fn staged(&self) -> &Staged {
		&self.staged
	}

	/// The poller, once the service was mounted.
	#[must_use]
	pub fn poller(&self) -> Option<Arc<Poller>> {
		self.poller.get().cloned()
	}
}

impl fmt::Debug for Downloads {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Downloads")
			.field("tick", &self.tick)
			.finish_non_exhaustive()
	}
}

/// What `GET /api/v1/downloads/status` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-status.ts"))]
pub struct DownloadsStatus {
	/// How many times the heartbeat job ran.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub beats: i64,
	/// When it last ran, in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_beat_at: Option<i64>,
	/// The download clients the service reads, by name.
	pub clients: Vec<StatusClient>,
}

/// One client in [`DownloadsStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "downloads-status.ts"))]
pub struct StatusClient {
	pub kind: Kind,
	pub name: String,
}

/// The heartbeat as the table holds it: the runs and the last one.
async fn heartbeat(db: &ServiceDatabase) -> Result<(i64, Option<i64>), DbError> {
	db.read(|connection| {
		let row = connection
			.query_row(
				"SELECT beats, beat_at FROM downloads_heartbeat WHERE id = 1",
				[],
				|row| Ok((row.get(0)?, row.get(1)?)),
			)
			.optional()?;

		Ok::<_, DbError>(row.map_or((0, None), |(beats, at)| (beats, Some(at))))
	})
	.await
}

/// What a route answers when it has no answer.
#[derive(Serialize)]
struct Unanswered {
	error: &'static str,
	message: String,
}

fn refusal(status: StatusCode, error: &'static str, message: impl Into<String>) -> Response {
	json(
		status,
		&Unanswered {
			error,
			message: message.into(),
		},
	)
}

async fn status(context: Context) -> Response {
	match heartbeat(context.db()).await {
		Ok((beats, last_beat_at)) => json(
			StatusCode::OK,
			&DownloadsStatus {
				beats,
				last_beat_at,
				clients: context
					.apps()
					.names()
					.into_iter()
					.map(|(kind, name)| StatusClient {
						kind,
						name: name.to_string(),
					})
					.collect(),
			},
		),
		Err(error) => refusal(
			StatusCode::SERVICE_UNAVAILABLE,
			"unavailable",
			error.to_string(),
		),
	}
}

/// The list's query, from the request's.
fn raw_query(query: Option<&str>) -> RawQuery {
	let mut raw = RawQuery::default();

	for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
		let value = Some(value.into_owned());

		match &*key {
			"state" => raw.state = value,
			"client" => raw.client = value,
			"q" => raw.q = value,
			"reference" => raw.reference = value,
			"sort" => raw.sort = value,
			"dir" => raw.dir = value,
			"page" => raw.page = value,
			"per" => raw.per = value,
			_ => {}
		}
	}

	raw
}

/// `GET /transfers`: one page of every client's transfers, and every client's panel.
async fn transfers(context: Context, poller: Arc<Poller>, request: Request) -> Response {
	let query = ListQuery::from(raw_query(request.uri().query()));
	let look = poller.view(&context, Instant::now() + POLL_DEADLINE).await;
	let mut answer = model::page(query, &look.rows(), look.panels(), look.at());
	let ids: Vec<String> = answer
		.transfers
		.iter()
		.map(|transfer| transfer.id.clone())
		.collect();
	answer.verdicts = context.verdicts().of(&ids).await;

	json(StatusCode::OK, &answer)
}

/// `GET /transfers/{client}/{id}`: one transfer with its files, trackers and peers.
async fn transfer(
	context: Context,
	poller: Arc<Poller>,
	Path((name, id)): Path<(String, String)>,
) -> Response {
	let deadline = Instant::now() + POLL_DEADLINE;

	match poller.transfer(&context, &name, &id, deadline).await {
		Ok(look) => {
			let mut answer = TransferAnswer::new(
				&look.client.name,
				look.client.kind,
				&look.detail,
				Some(look.panel),
				look.at,
				transfer_topic(&name, &id),
			);
			answer.verdicts = context
				.verdicts()
				.of(std::slice::from_ref(&answer.transfer.id))
				.await;

			json(StatusCode::OK, &answer)
		}
		Err(Missing::NoClient) => refusal(
			StatusCode::NOT_FOUND,
			"not_found",
			format!("No download client is called {name}."),
		),
		// An id the client cannot have is a transfer it does not have
		Err(Missing::Gone) => refusal(
			StatusCode::NOT_FOUND,
			"gone",
			format!("{name} has no such transfer."),
		),
		Err(Missing::Busy(wait)) => {
			let seconds = wait.as_secs().max(1);
			let mut response = refusal(
				StatusCode::SERVICE_UNAVAILABLE,
				"busy",
				format!(
					"{name} was asked as much as it may be just now. Try again in {seconds} s."
				),
			);

			if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
				response.headers_mut().insert(header::RETRY_AFTER, value);
			}

			response
		}
		Err(Missing::Failed(error)) => refusal(
			StatusCode::BAD_GATEWAY,
			"client_failed",
			format!("{name} did not tell: {}", model::problem_of(&error)),
		),
	}
}

/// What `GET /magnet` and `POST /files` answer: what an addition of it is aimed at, for the
/// proposal that adds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdditionTarget {
	/// `download` for a magnet link, named by its torrent hash; `torrent_file` for a file, named
	/// by its SHA-256.
	pub kind: String,
	pub id: String,
	/// For a file: the torrent's info-hash, which the proposal that adds it names as its
	/// `infoHash`.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub info_hash: Option<String>,
}

/// `GET /magnet?link=…`: what adding the link is aimed at, read as the client's tentacle reads
/// it. Nothing is sent to a client.
fn magnet(query: Option<&str>) -> Response {
	let link = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
		.find(|(key, _)| key == "link")
		.map_or_else(String::new, |(_, value)| value.into_owned());

	match octarr_tentacles::download::parse_magnet(&link) {
		Ok(magnet) => json(
			StatusCode::OK,
			&AdditionTarget {
				kind: magnet.target.kind,
				id: magnet.target.id,
				info_hash: None,
			},
		),
		Err(why) => refusal(
			StatusCode::UNPROCESSABLE_ENTITY,
			"not_a_magnet",
			format!("That is {why}."),
		),
	}
}

/// `POST /files`: keeps a torrent file for the action that adds it, and says what that action
/// names. A script with `act:a1` sends one; nothing is sent to a client.
fn stage(staged: &Staged, file: &Bytes) -> Response {
	match staged.stage(file.to_vec()) {
		Ok(staged) => json(
			StatusCode::OK,
			&AdditionTarget {
				kind: staged.target.kind,
				id: staged.target.id,
				info_hash: Some(staged.info_hash),
			},
		),
		Err(refused) => refusal(
			StatusCode::UNPROCESSABLE_ENTITY,
			"refused",
			refused.as_str(),
		),
	}
}

/// "1.5 MB/s": a rate for a headline.
fn rate(bytes_per_second: u64) -> String {
	const UNITS: [&str; 5] = ["B/s", "kB/s", "MB/s", "GB/s", "TB/s"];
	let mut value = bytes_per_second;
	let mut tenths = 0;
	let mut unit = 0;

	while value >= 1000 && unit + 1 < UNITS.len() {
		tenths = (value % 1000) / 100;
		value /= 1000;
		unit += 1;
	}

	let unit = UNITS.get(unit).copied().unwrap_or("B/s");

	if unit == "B/s" || value >= 10 {
		format!("{value} {unit}")
	} else {
		format!("{value}.{tenths} {unit}")
	}
}

/// Counts the transfers from cached answers for the Home summary. The open library reads live
/// numbers through `/active`. A client that did not answer makes the summary ask for attention,
/// and the others still count. Before any page asked, it says so.
fn summarize(context: &Context, poller: &Poller) -> Summary {
	let look = poller.cached(context);

	if look.is_unasked() {
		return Summary::new(
			SummaryStatus::Ok,
			"Not asked yet: the clients are asked while Home or a Downloads page is open",
		);
	}

	let panels = look.panels();
	let rows = look.rows();
	let active = rows.iter().filter(|row| row.state.is_active()).count();
	let seeding = rows
		.iter()
		.filter(|row| row.state == DownloadState::Seeding)
		.count();
	let troubled = rows.iter().filter(|row| row.state.is_troubled()).count();
	let silent: Vec<&str> = panels
		.iter()
		.filter(|panel| !matches!(panel.health, ClientHealth::Ok | ClientHealth::Unknown))
		.map(|panel| panel.name.as_str())
		.collect();
	let answering = panels
		.iter()
		.filter(|panel| panel.health == ClientHealth::Ok)
		.count();
	let down: u64 = panels.iter().filter_map(|panel| panel.download_speed).sum();
	let up: u64 = panels.iter().filter_map(|panel| panel.upload_speed).sum();

	let summary = if !silent.is_empty() {
		Summary::new(
			SummaryStatus::Attention,
			format!("No good answer from {}", silent.join(", ")),
		)
	} else if troubled > 0 {
		Summary::new(
			SummaryStatus::Attention,
			format!("{troubled} of {} transfers need a look", rows.len()),
		)
	} else {
		let noun = if answering == 1 { "client" } else { "clients" };

		Summary::new(
			SummaryStatus::Ok,
			format!(
				"{} transfers in {answering} {noun}, down {}, up {}",
				rows.len(),
				rate(down),
				rate(up)
			),
		)
	};

	summary
		.fact("Active", active)
		.fact("Seeding", seeding)
		.fact("Need a look", troubled)
		.fact("Clients answering", answering)
}

/// One beat: the row says when, and how many there were.
async fn beat(db: ServiceDatabase, beats: Counter<0>, now: i64) -> Result<(), JobError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO downloads_heartbeat (id, beat_at, beats) VALUES (1, ?1, 1)
			ON CONFLICT (id) DO UPDATE SET beat_at = excluded.beat_at, beats = beats + 1",
			[now],
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	beats.inc([]);

	Ok(())
}

impl Service for Downloads {
	fn id(&self) -> &'static str {
		ID
	}

	fn title(&self) -> &'static str {
		"Downloads"
	}

	fn needs(&self) -> Needs {
		Needs::new().one_of(KINDS)
	}

	fn migrations(&self) -> MigrationSet {
		MIGRATIONS
	}

	fn navigation(&self) -> Vec<NavEntry> {
		vec![NavEntry::new("Downloads", "/downloads/", 20)]
	}

	fn routes(&self, context: &Context) -> Result<Router, MountError> {
		let polls = context.metrics().counter(
			"polls_total",
			"Asks of a download client that read something, by why: a page watched, or one was drawn",
			["why"],
		)?;
		let poller = Arc::clone(
			self.poller
				.get_or_init(|| Arc::new(Poller::new(self.tick, polls))),
		);

		// The loop that asks the clients while a page watches starts with the routes, once, at
		// boot, and ends as the engine stops. Outside a runtime there is no page to watch
		if let Ok(runtime) = tokio::runtime::Handle::try_current() {
			runtime.spawn(Arc::clone(&poller).watch(context.clone()));
		}

		// Once: a reload mounts no service again, and the kernel takes each playbook once
		if self.registered.set(()).is_ok() {
			actions::register_with_poller(context, &self.staged, Some(&poller))
				.map_err(|error| MountError(format!("its playbooks: {error}")))?;
		}

		let staged = self.staged.clone();
		let on_status = context.clone();
		let (on_list, list_poller) = (context.clone(), Arc::clone(&poller));
		let (on_active, active_poller) = (context.clone(), Arc::clone(&poller));
		let (on_one, one_poller) = (context.clone(), poller);

		Ok(Router::new()
			.route("/status", get(move || status(on_status.clone())))
			.route(
				"/active",
				get(move || {
					let context = on_active.clone();
					let poller = Arc::clone(&active_poller);
					async move {
						let look = poller
							.view(&context, Instant::now() + Duration::from_secs(2))
							.await;
						json(StatusCode::OK, &crate::active::answer(&look))
					}
				}),
			)
			.route(
				"/transfers",
				get(move |request: Request| {
					transfers(on_list.clone(), Arc::clone(&list_poller), request)
				}),
			)
			.route(
				"/magnet",
				get(|request: Request| async move { magnet(request.uri().query()) }),
			)
			.route(
				"/files",
				post(
					move |_: RequireScope<scope::ActA1>, file: Bytes| async move {
						stage(&staged, &file)
					},
				)
				// As much as the front door takes and no more, where axum's own default is larger
				.layer(DefaultBodyLimit::max(actions::STAGED_FILE_MAX)),
			)
			.route(
				"/transfers/{client}/{id}",
				get(move |path: Path<(String, String)>| {
					transfer(on_one.clone(), Arc::clone(&one_poller), path)
				}),
			))
	}

	fn jobs(&self, context: &Context) -> Result<Vec<Job>, MountError> {
		let db = context.db().clone();
		let beats = context.metrics().counter(
			"heartbeats_total",
			"Runs of the downloads service's heartbeat job",
			[],
		)?;

		Ok(vec![context.job(
			"heartbeat",
			HEARTBEAT_EVERY,
			move |job| beat(db.clone(), beats.clone(), job.now_ms()),
		)])
	}

	fn summary<'a>(
		&'a self,
		context: &'a Context,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<Summary, SummaryError>> {
		Box::pin(async move {
			let Some(poller) = self.poller.get() else {
				return Err(SummaryError::new("not mounted"));
			};

			Ok(summarize(context, poller))
		})
	}
}
