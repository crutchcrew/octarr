//! The healer as a service of the head: what it needs, its table, its route, its job, its page
//! and what it says on Home. The work of healing grows on this; for now the service proves the
//! contract end to end with reads alone.

#[cfg(test)]
mod tests;

use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use octarr_core::apps::Kind;
use octarr_core::db::rusqlite::OptionalExtension as _;
use octarr_core::db::{DbError, MigrationSet, ServiceDatabase};
use octarr_core::jobs::{Job, JobError};
use octarr_core::metrics::Counter;
use octarr_core::service::{
	BoxFuture, Context, MountError, NavEntry, Needs, Service, Summary, SummaryError, SummaryStatus,
	json,
};
use octarr_tentacles::Instant;
use octarr_tentacles::radarr::Radarr;
use octarr_tentacles::sonarr::Sonarr;
use serde::Serialize;

const ID: &str = "healer";

/// How often the heartbeat job runs.
const HEARTBEAT_EVERY: Duration = Duration::from_mins(5);

const MIGRATIONS: MigrationSet = MigrationSet::new(
	ID,
	&[octarr_core::migration!("migrations/0001_heartbeat.sql")],
);

/// The healer service.
#[derive(Debug, Clone, Copy, Default)]
pub struct Healer;

/// What `GET /api/v1/healer/status` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-status.ts"))]
pub struct HealerStatus {
	/// How many times the heartbeat job ran.
	#[cfg_attr(feature = "ts", ts(type = "number"))]
	pub beats: i64,
	/// When it last ran, in Unix milliseconds.
	#[cfg_attr(feature = "ts", ts(type = "number | null"))]
	pub last_beat_at: Option<i64>,
	/// The apps the healer reaches, by name: the Sonarrs and Radarrs it needs one of, and the
	/// others it uses.
	pub apps: Vec<StatusApp>,
}

/// One app in [`HealerStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "healer-status.ts"))]
pub struct StatusApp {
	pub kind: Kind,
	pub name: String,
}

/// What the status route answers when the database does not.
#[derive(Serialize)]
struct Unanswered {
	error: &'static str,
	message: String,
}

/// The heartbeat as the table holds it: the runs and the last one.
async fn heartbeat(db: &ServiceDatabase) -> Result<(i64, Option<i64>), DbError> {
	db.read(|connection| {
		let row = connection
			.query_row(
				"SELECT beats, beat_at FROM healer_heartbeat WHERE id = 1",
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
			&HealerStatus {
				beats,
				last_beat_at,
				apps: context
					.apps()
					.names()
					.into_iter()
					.map(|(kind, name)| StatusApp {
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

/// Counts what each Sonarr and Radarr holds. One that does not answer makes the summary ask for
/// attention, and the others still count.
async fn summarize(context: &Context, deadline: Instant) -> Result<Summary, SummaryError> {
	let apps = context.apps();
	let mut series = 0;
	let mut movies = 0;
	let mut silent = Vec::new();

	for sonarr in apps.all::<Sonarr>() {
		match sonarr.client.series(deadline).await {
			Ok(list) => series += list.len(),
			Err(_) => silent.push(sonarr.name.to_string()),
		}
	}

	for radarr in apps.all::<Radarr>() {
		match radarr.client.movies(deadline).await {
			Ok(list) => movies += list.len(),
			Err(_) => silent.push(radarr.name.to_string()),
		}
	}

	let (beats, _) = heartbeat(context.db()).await?;
	let summary = if silent.is_empty() {
		Summary::new(
			SummaryStatus::Ok,
			format!("Watching {series} series and {movies} movies"),
		)
	} else {
		Summary::new(
			SummaryStatus::Attention,
			format!("No answer from {}", silent.join(", ")),
		)
	};

	Ok(summary
		.fact("Series", series)
		.fact("Movies", movies)
		.fact("Heartbeats", usize::try_from(beats).unwrap_or(0)))
}

/// One beat: the row says when, and how many there were.
async fn beat(db: ServiceDatabase, beats: Counter<0>, now: i64) -> Result<(), JobError> {
	db.write(move |tx| {
		tx.execute(
			"INSERT INTO healer_heartbeat (id, beat_at, beats) VALUES (1, ?1, 1)
			ON CONFLICT (id) DO UPDATE SET beat_at = excluded.beat_at, beats = beats + 1",
			[now],
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	beats.inc([]);

	Ok(())
}

impl Service for Healer {
	fn id(&self) -> &'static str {
		ID
	}

	fn title(&self) -> &'static str {
		"Healer"
	}

	fn needs(&self) -> Needs {
		Needs::new().one_of([Kind::Sonarr, Kind::Radarr]).uses([
			Kind::Prowlarr,
			Kind::Seerr,
			Kind::Jellyfin,
			Kind::Bazarr,
		])
	}

	fn migrations(&self) -> MigrationSet {
		MIGRATIONS
	}

	fn navigation(&self) -> Vec<NavEntry> {
		vec![NavEntry::new("Healer", "/healer/", 10)]
	}

	fn routes(&self, context: &Context) -> Result<Router, MountError> {
		let context = context.clone();
		let router = Router::new().route("/status", get(move || status(context.clone())));

		// A route that panics, for the end-to-end suite to show that a panic stays with the
		// service. A release build has no such route.
		#[cfg(debug_assertions)]
		let router = router.route("/panic", get(|| async { panic_on_purpose() }));

		Ok(router)
	}

	fn jobs(&self, context: &Context) -> Result<Vec<Job>, MountError> {
		let db = context.db().clone();
		let beats = context.metrics().counter(
			"heartbeats_total",
			"Runs of the healer's heartbeat job",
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

#[cfg(debug_assertions)]
fn panic_on_purpose() -> &'static str {
	panic!("the healer's test route panics on purpose")
}
