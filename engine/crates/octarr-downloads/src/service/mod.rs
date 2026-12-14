//! The downloads list as a service of the head: what it needs, its table, its route, its job, its
//! page and what it says on Home. It reads every download client through the one
//! [`DownloadClient`] trait, so a new client needs nothing here.

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use octarr_core::apps::{Apps, Kind};
use octarr_core::db::rusqlite::OptionalExtension as _;
use octarr_core::db::{DbError, MigrationSet, ServiceDatabase};
use octarr_core::jobs::{Job, JobError};
use octarr_core::metrics::Counter;
use octarr_core::service::{
	BoxFuture, Context, MountError, NavEntry, Needs, Service, Summary, SummaryError, SummaryStatus,
	json,
};
use octarr_tentacles::Instant;
use octarr_tentacles::download::{DownloadClient, TransferState};
use octarr_tentacles::qbittorrent::QBittorrent;
use octarr_tentacles::transmission::Transmission;
use serde::Serialize;

const ID: &str = "downloads";

/// How often the heartbeat job runs.
const HEARTBEAT_EVERY: Duration = Duration::from_mins(5);

const MIGRATIONS: MigrationSet = MigrationSet::new(
	ID,
	&[octarr_core::migration!("migrations/0001_heartbeat.sql")],
);

/// The downloads service.
#[derive(Debug, Clone, Copy, Default)]
pub struct Downloads;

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

/// What the status route answers when the database does not.
#[derive(Serialize)]
struct Unanswered {
	error: &'static str,
	message: String,
}

/// Every download client configured, whatever its kind, by name.
fn clients(apps: &Apps) -> Vec<(Arc<str>, Arc<dyn DownloadClient>)> {
	let mut clients: Vec<(Arc<str>, Arc<dyn DownloadClient>)> = Vec::new();

	for one in apps.all::<QBittorrent>() {
		clients.push((one.name, one.client));
	}

	for one in apps.all::<Transmission>() {
		clients.push((one.name, one.client));
	}

	clients.sort_by(|a, b| a.0.cmp(&b.0));
	clients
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
		Err(error) => json(
			StatusCode::SERVICE_UNAVAILABLE,
			&Unanswered {
				error: "unavailable",
				message: error.to_string(),
			},
		),
	}
}

/// Counts the transfers of every client by what they are doing. A client that does not answer
/// makes the summary ask for attention, and the others still count.
async fn summarize(context: &Context, deadline: Instant) -> Result<Summary, SummaryError> {
	let clients = clients(&context.apps());
	let mut active = 0;
	let mut seeding = 0;
	let mut troubled = 0;
	let mut total = 0;
	let mut silent = Vec::new();

	for (name, client) in &clients {
		let Ok(transfers) = client.list(deadline).await else {
			silent.push(name.to_string());
			continue;
		};

		total += transfers.len();

		for transfer in transfers {
			match transfer.state {
				TransferState::Downloading | TransferState::Metadata | TransferState::Queued => {
					active += 1;
				}
				TransferState::Seeding => seeding += 1,
				TransferState::Stalled | TransferState::Error | TransferState::MissingFiles => {
					troubled += 1;
				}
				_ => {}
			}
		}
	}

	let summary = if !silent.is_empty() {
		Summary::new(
			SummaryStatus::Attention,
			format!("No answer from {}", silent.join(", ")),
		)
	} else if troubled > 0 {
		Summary::new(
			SummaryStatus::Attention,
			format!("{troubled} of {total} transfers need a look"),
		)
	} else {
		let noun = if clients.len() == 1 {
			"client"
		} else {
			"clients"
		};

		Summary::new(
			SummaryStatus::Ok,
			format!("{total} transfers in {} {noun}", clients.len()),
		)
	};

	Ok(summary
		.fact("Downloading", active)
		.fact("Seeding", seeding)
		.fact("Need a look", troubled))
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
		Needs::new().one_of([Kind::QBittorrent, Kind::Transmission])
	}

	fn migrations(&self) -> MigrationSet {
		MIGRATIONS
	}

	fn navigation(&self) -> Vec<NavEntry> {
		vec![NavEntry::new("Downloads", "/downloads/", 20)]
	}

	fn routes(&self, context: &Context) -> Result<Router, MountError> {
		let context = context.clone();

		Ok(Router::new().route("/status", get(move || status(context.clone()))))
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
		deadline: Instant,
	) -> BoxFuture<'a, Result<Summary, SummaryError>> {
		Box::pin(summarize(context, deadline))
	}
}
