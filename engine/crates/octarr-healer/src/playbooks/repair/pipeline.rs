//! What the playbooks read from the apps and send to them: [`Pipeline`]. The live one goes through
//! the tentacles of the apps the configuration names, each write with the permit the kernel lent
//! for it; a test puts its own in its place.

use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::{HandlerError, WritePermit};
use octarr_core::service::{BoxFuture, Context};
use octarr_tentacles::Instant;
use octarr_tentacles::download::{Capabilities, DownloadClient, QueueMove, TransferState};
use octarr_tentacles::http::Error;
use octarr_tentacles::qbittorrent::QBittorrent;
use octarr_tentacles::radarr::Radarr;
use octarr_tentacles::sonarr::{Release, Removal, Sonarr};
use octarr_tentacles::transmission::Transmission;

/// How long one read or write of a playbook may take.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// One row of an arr's queue, as a playbook reads it again before and after its call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RowFacts {
	pub id: i64,
	/// The client's id of its transfer, upper-cased as the arr writes it.
	pub download_id: Option<String>,
	pub title: Option<String>,
	pub series_id: Option<i64>,
	pub episode_id: Option<i64>,
	pub movie_id: Option<i64>,
	/// Whether its episode or movie has a file already.
	pub has_file: bool,
	/// The download client that holds it, as the arr names it.
	pub client: Option<String>,
}

/// One transfer of a download client, as a playbook reads it again.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferFacts {
	pub id: String,
	pub state: TransferState,
	/// From 0 to 1.
	pub progress: f64,
	pub downloaded: u64,
	pub size: u64,
	pub seeds: Option<u32>,
	pub private: Option<bool>,
	pub category: Option<String>,
	pub queue_position: Option<u32>,
}

/// One transfer and the queue it is in, from a single listing.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Queue {
	/// The transfer; `None` when the client does not hold it.
	pub transfer: Option<TransferFacts>,
	/// The lowest and the highest place the client lists: one client counts from 0, another
	/// from 1. `None` when it lists no places.
	pub ends: Option<(u32, u32)>,
}

impl Queue {
	/// The transfer `id` and the ends of the queue, both from `listing`.
	#[must_use]
	pub fn of<'a>(id: &str, listing: impl IntoIterator<Item = &'a TransferFacts>) -> Self {
		let mut queue = Self::default();

		for transfer in listing {
			if let Some(place) = transfer.queue_position {
				queue.ends = Some(match queue.ends {
					Some((first, last)) => (first.min(place), last.max(place)),
					None => (place, place),
				});
			}

			if transfer.id.eq_ignore_ascii_case(id) {
				queue.transfer = Some(transfer.clone());
			}
		}

		queue
	}
}

/// What an interactive search is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
	Episode(i64),
	Season { series: i64, season: i64 },
	Movie(i64),
}

/// A client's action on one transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientAct {
	Pause,
	Resume,
	Recheck,
	Reorder(QueueMove),
}

/// Why a read or a write of a playbook failed, in words for the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortError {
	pub message: String,
	/// Whether the request certainly never left.
	pub not_sent: bool,
}

impl PortError {
	pub fn new(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			not_sent: false,
		}
	}

	pub fn not_sent(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
			not_sent: true,
		}
	}

	fn of(what: &str, error: &Error) -> Self {
		let message = format!("{what}: {:?}", error.class());

		match error {
			Error::Invalid(_)
			| Error::Unsupported(_)
			| Error::BreakerOpen { .. }
			| Error::Throttled { .. }
			| Error::Connect(_) => Self::not_sent(message),
			_ => Self::new(message),
		}
	}
}

impl std::fmt::Display for PortError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.message)
	}
}

impl std::error::Error for PortError {}

impl From<PortError> for HandlerError {
	fn from(error: PortError) -> Self {
		if error.not_sent {
			Self::not_sent(error.message)
		} else {
			Self::new(error.message)
		}
	}
}

type Answer<'a, T> = BoxFuture<'a, Result<T, PortError>>;

/// A client's transfer as a playbook reads it.
fn facts_of(transfer: &octarr_tentacles::download::Transfer) -> TransferFacts {
	TransferFacts {
		id: transfer.id.as_str().to_owned(),
		state: transfer.state,
		progress: transfer.progress,
		downloaded: transfer.downloaded,
		size: transfer.size,
		seeds: transfer.seeds,
		private: transfer.private,
		category: transfer.category.clone(),
		queue_position: transfer.queue_position,
	}
}

/// The apps as the playbooks see them.
pub trait Pipeline: Send + Sync + 'static {
	/// Every row of the arr `app`'s queue.
	fn rows<'a>(&'a self, app: &'a str) -> Answer<'a, Vec<RowFacts>>;

	/// The row `id` of the arr `app`'s queue as the arr has it now, never a copy kept, with
	/// whether its episode or movie has a file as the arr says now. `None` when the queue has no
	/// such row. What a removal is checked against, before it is sent and after.
	///
	/// # Errors
	///
	/// When the queue, or the movie of a Radarr row, can't be read.
	fn row<'a>(&'a self, app: &'a str, id: i64) -> Answer<'a, Option<RowFacts>>;

	/// Every row of every configured arr's queue that carries the download `id`, by arr, each
	/// read now with whether its episode or movie has a file: the rows one transfer serves.
	///
	/// # Errors
	///
	/// When any arr's queue, or the movie of a Radarr row, can't be read, or a queue moved while
	/// its pages were walked: then nobody can say what else the transfer is for.
	fn served<'a>(&'a self, id: &'a str) -> Answer<'a, Vec<(String, RowFacts)>>;

	/// One transfer of the client `client` as the client has it now; `None` when the client
	/// does not hold it.
	fn transfer<'a>(&'a self, client: &'a str, id: &'a str) -> Answer<'a, Option<TransferFacts>>;

	/// Whether a download client is configured under `name`, spelled exactly so.
	fn knows_client(&self, name: &str) -> bool;

	/// Every configured client that holds the transfer `id`, by name, each with the transfer as
	/// it reads now: what an arr's row may point at, found by octarr itself and never taken
	/// from a caller. Two clients can hold the same hash.
	///
	/// # Errors
	///
	/// When any client does not answer: then nobody can say which copies there are.
	fn holders<'a>(&'a self, id: &'a str) -> Answer<'a, Vec<(String, TransferFacts)>>;

	/// The transfer `id` and the queue it is in, both from one listing of the client `client`
	/// as it reads now: a place and the ends it is judged against must be of the same moment.
	fn queue_of<'a>(&'a self, client: &'a str, id: &'a str) -> Answer<'a, Queue>;

	/// What the client `client` can do, probed from it.
	fn capabilities<'a>(&'a self, client: &'a str) -> Answer<'a, Capabilities>;

	/// How many transfers the download clients hold together: what a removal keeps track of,
	/// for the share of it one list may name.
	fn tracked(&self) -> Answer<'_, u64>;

	/// The free space where the client `client` saves; `None` when it does not say.
	fn free_space<'a>(&'a self, client: &'a str) -> Answer<'a, Option<u64>>;

	/// What an interactive search of `app` finds for `scope`. A read, paced as a search.
	fn releases<'a>(&'a self, app: &'a str, scope: Scope) -> Answer<'a, Vec<Release>>;

	/// Whether the season is monitored; `None` when the series has no such season.
	fn season_monitored<'a>(
		&'a self,
		app: &'a str,
		series: i64,
		season: i64,
	) -> Answer<'a, Option<bool>>;

	fn grab<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		indexer_id: i64,
		guid: &'a str,
	) -> Answer<'a, ()>;

	fn remove_row<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		id: i64,
		removal: Removal,
	) -> Answer<'a, ()>;

	fn monitor_season<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		series: i64,
		season: i64,
	) -> Answer<'a, ()>;

	fn client_act<'a>(
		&'a self,
		permit: &'a WritePermit,
		client: &'a str,
		id: &'a str,
		act: ClientAct,
	) -> Answer<'a, ()>;
}

/// The pipeline of the apps the configuration names now.
#[derive(Debug, Clone)]
pub struct Live {
	context: Context,
}

impl Live {
	#[must_use]
	pub const fn new(context: Context) -> Self {
		Self { context }
	}

	fn deadline() -> Instant {
		Instant::now() + CALL_TIMEOUT
	}

	fn client(&self, name: &str) -> Result<Arc<dyn DownloadClient>, PortError> {
		let apps = self.context.apps();

		if let Some(client) = apps.get::<QBittorrent>(name) {
			return Ok(client);
		}

		apps.get::<Transmission>(name)
			.map(|client| client as Arc<dyn DownloadClient>)
			.ok_or_else(|| PortError::not_sent(format!("no download client is called {name}")))
	}

	/// Every configured download client, by name.
	fn clients(&self) -> Vec<(String, Arc<dyn DownloadClient>)> {
		let apps = self.context.apps();
		let mut clients: Vec<(String, Arc<dyn DownloadClient>)> = Vec::new();
		clients.extend(
			apps.all::<QBittorrent>()
				.into_iter()
				.map(|app| (app.name.to_string(), app.client as Arc<dyn DownloadClient>)),
		);
		clients.extend(
			apps.all::<Transmission>()
				.into_iter()
				.map(|app| (app.name.to_string(), app.client as Arc<dyn DownloadClient>)),
		);
		clients
	}

	fn arr(&self, name: &str) -> Result<Arr, PortError> {
		let apps = self.context.apps();

		if let Some(sonarr) = apps.get::<Sonarr>(name) {
			return Ok(Arr::Sonarr(sonarr));
		}

		apps.get::<Radarr>(name)
			.map(Arr::Radarr)
			.ok_or_else(|| PortError::not_sent(format!("no Sonarr or Radarr is called {name}")))
	}
}

enum Arr {
	Sonarr(Arc<Sonarr>),
	Radarr(Arc<Radarr>),
}

fn episode_row(row: &octarr_tentacles::sonarr::QueueItem) -> RowFacts {
	RowFacts {
		id: row.id,
		download_id: row.download_id.clone(),
		title: row.title.clone(),
		series_id: row.series_id,
		episode_id: row.episode_id,
		movie_id: None,
		has_file: row.episode_has_file,
		client: row.download_client.clone(),
	}
}

/// A Radarr row: the queue does not say whether its movie has a file, so `has_file` is only
/// what [`Pipeline::row`] reads of the movie itself.
fn movie_row(row: &octarr_tentacles::radarr::QueueItem) -> RowFacts {
	RowFacts {
		id: row.id,
		download_id: row.download_id.clone(),
		title: row.title.clone(),
		series_id: None,
		episode_id: None,
		movie_id: row.movie_id,
		has_file: false,
		client: row.download_client.clone(),
	}
}

impl Pipeline for Live {
	fn rows<'a>(&'a self, app: &'a str) -> Answer<'a, Vec<RowFacts>> {
		Box::pin(async move {
			let deadline = Self::deadline();

			match self.arr(app)? {
				Arr::Sonarr(sonarr) => {
					let queue = sonarr
						.queue(deadline)
						.await
						.map_err(|error| PortError::of("the queue could not be read", &error))?;

					Ok(queue.records.iter().map(episode_row).collect())
				}
				Arr::Radarr(radarr) => {
					let queue = radarr
						.queue(deadline)
						.await
						.map_err(|error| PortError::of("the queue could not be read", &error))?;

					Ok(queue.records.iter().map(movie_row).collect())
				}
			}
		})
	}

	fn row<'a>(&'a self, app: &'a str, id: i64) -> Answer<'a, Option<RowFacts>> {
		Box::pin(async move {
			let deadline = Self::deadline();
			let unread = |error: &Error| PortError::of("the queue could not be read", error);

			match self.arr(app)? {
				Arr::Sonarr(sonarr) => Ok(sonarr
					.queue_now(deadline)
					.await
					.map_err(|error| unread(&error))?
					.records
					.iter()
					.find(|row| row.id == id)
					.map(episode_row)),
				Arr::Radarr(radarr) => {
					let queue = radarr
						.queue_now(deadline)
						.await
						.map_err(|error| unread(&error))?;
					let Some(mut row) =
						queue.records.iter().find(|row| row.id == id).map(movie_row)
					else {
						return Ok(None);
					};

					// A row for no movie of the library has no file to keep
					if let Some(movie) = row.movie_id {
						row.has_file = radarr
							.movie_now(movie, deadline)
							.await
							.map_err(|error| PortError::of("the movie could not be read", &error))?
							.has_file;
					}

					Ok(Some(row))
				}
			}
		})
	}

	fn served<'a>(&'a self, id: &'a str) -> Answer<'a, Vec<(String, RowFacts)>> {
		Box::pin(async move {
			let deadline = Self::deadline();
			let apps = self.context.apps();
			let unread = |error: &Error| PortError::of("a queue could not be read", error);
			// A walk that saw the queue move may have missed a row the download still serves
			let shifted = || PortError::new("a queue moved while it was read");
			let carries = |download: Option<&String>| {
				download.is_some_and(|download| download.eq_ignore_ascii_case(id))
			};
			let mut served = Vec::new();

			for sonarr in apps.all::<Sonarr>() {
				let queue = sonarr
					.client
					.queue_now(deadline)
					.await
					.map_err(|error| unread(&error))?;
				if queue.shift_seen {
					return Err(shifted());
				}
				served.extend(
					queue
						.records
						.iter()
						.filter(|row| carries(row.download_id.as_ref()))
						.map(|row| (sonarr.name.to_string(), episode_row(row))),
				);
			}

			for radarr in apps.all::<Radarr>() {
				let queue = radarr
					.client
					.queue_now(deadline)
					.await
					.map_err(|error| unread(&error))?;
				if queue.shift_seen {
					return Err(shifted());
				}

				for row in queue
					.records
					.iter()
					.filter(|row| carries(row.download_id.as_ref()))
				{
					let mut row = movie_row(row);
					if let Some(movie) = row.movie_id {
						row.has_file = radarr
							.client
							.movie_now(movie, deadline)
							.await
							.map_err(|error| PortError::of("a movie could not be read", &error))?
							.has_file;
					}
					served.push((radarr.name.to_string(), row));
				}
			}

			Ok(served)
		})
	}

	fn transfer<'a>(&'a self, client: &'a str, id: &'a str) -> Answer<'a, Option<TransferFacts>> {
		Box::pin(async move {
			let list = self
				.client(client)?
				.list_now(Self::deadline())
				.await
				.map_err(|error| PortError::of("the client could not be read", &error))?;

			Ok(list
				.iter()
				.find(|transfer| transfer.id.as_str().eq_ignore_ascii_case(id))
				.map(facts_of))
		})
	}

	fn knows_client(&self, name: &str) -> bool {
		self.client(name).is_ok()
	}

	fn queue_of<'a>(&'a self, client: &'a str, id: &'a str) -> Answer<'a, Queue> {
		Box::pin(async move {
			let list = self
				.client(client)?
				.list_now(Self::deadline())
				.await
				.map_err(|error| PortError::of("the client could not be read", &error))?;
			let facts: Vec<TransferFacts> = list.iter().map(facts_of).collect();

			Ok(Queue::of(id, &facts))
		})
	}

	fn capabilities<'a>(&'a self, client: &'a str) -> Answer<'a, Capabilities> {
		Box::pin(async move {
			self.client(client)?
				.capabilities(Self::deadline())
				.await
				.map_err(|error| PortError::of("the client's abilities could not be read", &error))
		})
	}

	fn holders<'a>(&'a self, id: &'a str) -> Answer<'a, Vec<(String, TransferFacts)>> {
		Box::pin(async move {
			let mut holders = Vec::new();

			// Every client, each read now: one that does not answer could be holding a copy
			for (name, client) in self.clients() {
				let list = client
					.list_now(Self::deadline())
					.await
					.map_err(|error| PortError::of("a client could not be read", &error))?;

				holders.extend(
					list.iter()
						.filter(|transfer| transfer.id.as_str().eq_ignore_ascii_case(id))
						.map(|transfer| (name.clone(), facts_of(transfer))),
				);
			}

			Ok(holders)
		})
	}

	fn tracked(&self) -> Answer<'_, u64> {
		Box::pin(async move {
			let mut total = 0_u64;

			for (_, client) in self.clients() {
				let list = client
					.list(Self::deadline())
					.await
					.map_err(|error| PortError::of("a client could not be read", &error))?;
				total = total.saturating_add(u64::try_from(list.len()).unwrap_or(u64::MAX));
			}

			Ok(total)
		})
	}

	fn free_space<'a>(&'a self, client: &'a str) -> Answer<'a, Option<u64>> {
		Box::pin(async move {
			let status = self.client(client)?.status(Self::deadline()).await;

			Ok(status.free_space)
		})
	}

	fn releases<'a>(&'a self, app: &'a str, scope: Scope) -> Answer<'a, Vec<Release>> {
		Box::pin(async move {
			let deadline = Self::deadline();
			let found = match (self.arr(app)?, scope) {
				(Arr::Sonarr(sonarr), Scope::Episode(id)) => {
					sonarr.releases_for_episode(id, deadline).await
				}
				(Arr::Sonarr(sonarr), Scope::Season { series, season }) => {
					sonarr.releases_for_season(series, season, deadline).await
				}
				(Arr::Radarr(radarr), Scope::Movie(id)) => {
					radarr.releases_for_movie(id, deadline).await
				}
				_ => return Err(PortError::not_sent("that search is not for this app")),
			};

			found.map_err(|error| PortError::of("the search could not be read", &error))
		})
	}

	fn season_monitored<'a>(
		&'a self,
		app: &'a str,
		series: i64,
		season: i64,
	) -> Answer<'a, Option<bool>> {
		Box::pin(async move {
			let Arr::Sonarr(sonarr) = self.arr(app)? else {
				return Err(PortError::not_sent("a movie has no seasons"));
			};
			let all = sonarr
				.series(Self::deadline())
				.await
				.map_err(|error| PortError::of("the series could not be read", &error))?;

			Ok(all
				.iter()
				.find(|one| one.id == series)
				.and_then(|one| {
					one.seasons
						.iter()
						.find(|entry| entry.season_number == season)
				})
				.map(|entry| entry.monitored))
		})
	}

	fn grab<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		indexer_id: i64,
		guid: &'a str,
	) -> Answer<'a, ()> {
		Box::pin(async move {
			let deadline = Self::deadline();
			let sent = match self.arr(app)? {
				Arr::Sonarr(sonarr) => sonarr.grab(permit, indexer_id, guid, deadline).await,
				Arr::Radarr(radarr) => radarr.grab(permit, indexer_id, guid, deadline).await,
			};

			sent.map_err(|error| PortError::of("the grab failed", &error))
		})
	}

	fn remove_row<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		id: i64,
		removal: Removal,
	) -> Answer<'a, ()> {
		Box::pin(async move {
			let deadline = Self::deadline();
			let sent = match self.arr(app)? {
				Arr::Sonarr(sonarr) => {
					sonarr
						.remove_from_queue(permit, id, removal, deadline)
						.await
				}
				Arr::Radarr(radarr) => {
					radarr
						.remove_from_queue(permit, id, removal, deadline)
						.await
				}
			};

			sent.map_err(|error| PortError::of("the removal failed", &error))
		})
	}

	fn monitor_season<'a>(
		&'a self,
		permit: &'a WritePermit,
		app: &'a str,
		series: i64,
		season: i64,
	) -> Answer<'a, ()> {
		Box::pin(async move {
			let Arr::Sonarr(sonarr) = self.arr(app)? else {
				return Err(PortError::not_sent("a movie has no seasons"));
			};

			sonarr
				.monitor_season(permit, series, season, Self::deadline())
				.await
				.map_err(|error| PortError::of("the season could not be monitored", &error))
		})
	}

	fn client_act<'a>(
		&'a self,
		permit: &'a WritePermit,
		client: &'a str,
		id: &'a str,
		act: ClientAct,
	) -> Answer<'a, ()> {
		Box::pin(async move {
			let client = self.client(client)?;
			let id = octarr_tentacles::download::TransferId::new(id);
			let deadline = Self::deadline();
			let sent = match act {
				ClientAct::Pause => client.pause(permit, &id, deadline).await,
				ClientAct::Resume => client.resume(permit, &id, deadline).await,
				ClientAct::Recheck => client.recheck(permit, &id, deadline).await,
				ClientAct::Reorder(to) => client.reorder(permit, &id, to, deadline).await,
			};

			sent.map_err(|error| PortError::of("the client refused", &error))
		})
	}
}
