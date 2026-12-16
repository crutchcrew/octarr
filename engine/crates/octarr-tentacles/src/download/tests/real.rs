//! The conformance suite against real clients.
//!
//! These tests are ignored unless asked for, and each needs a client that was set aside for
//! tests: a run adds and removes transfers and changes the client's queue settings. One is run
//! with:
//!
//! ```sh
//! cargo test -p octarr-tentacles -- --ignored --nocapture against_a_real_client
//! ```
//!
//! and finds its client in the environment, where `<CLIENT>` is `QBITTORRENT` or `TRANSMISSION`:
//!
//! - `OCTARR_TEST_<CLIENT>_URL`: the client's address. A test whose client has none does
//!   nothing and passes, unless `OCTARR_TEST_REQUIRE_REAL_CLIENTS` is set, as it is in CI.
//! - `OCTARR_TEST_<CLIENT>_HOST_DIR`: a directory this test writes the files to seed into.
//! - `OCTARR_TEST_<CLIENT>_CLIENT_DIR`: the same directory by the name the client knows it,
//!   which differs when the client runs in a container.
//! - `OCTARR_TEST_QBITTORRENT_API_KEY`: qBittorrent's API key.
//! - `OCTARR_TEST_TRANSMISSION_USER` and `OCTARR_TEST_TRANSMISSION_PASSWORD`: Transmission's
//!   credential, or neither for a daemon that asks for none.
//!
//! A real client reaches few states without peers, so the fixture makes them from two torrents:
//! one for a file it has put where the client looks, which the client checks and then seeds, and
//! one whose file is nowhere, which stalls. The run is one of [`conformance::Scope::RealClient`],
//! and the suite names the checks that scope leaves out.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use octarr_core::actions::WritePermit;
use serde_json::json;
use tokio::time::sleep;

use super::torrent::{self, TestTorrent};
use super::*;
use crate::BoxFuture;
use crate::download::conformance::{self, Fixture, Scope};
use crate::http::{Connector, Secret};
use crate::qbittorrent::{self, QBittorrent};
use crate::sync::lock;
use crate::transmission::{self, Transmission};

/// What makes a missing client a failure instead of a test that does nothing.
const REQUIRE: &str = "OCTARR_TEST_REQUIRE_REAL_CLIENTS";

/// The category the run puts a transfer in. qBittorrent has to know a category before it takes
/// one, so the test makes it. In Transmission it is a label, which needs no making.
const CATEGORY: &str = "octarr-conformance";

/// How long the client may take to delete the data of a transfer it was told to delete.
const DELETE_GRACE: Duration = Duration::from_secs(10);

/// The size of the file of each torrent: three pieces, the last one short.
const FILE_SIZE: usize = 40_000;

fn variable(name: &str) -> Option<String> {
	std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn required(name: &str) -> Result<String, String> {
	variable(name).ok_or_else(|| format!("{name} is not set"))
}

/// Lets every user read and write the file at `path`: a client in a container runs as a user of
/// its own.
#[cfg(unix)]
fn open(path: &std::path::Path) -> std::io::Result<()> {
	use std::os::unix::fs::PermissionsExt;

	std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))
}

#[cfg(not(unix))]
fn open(_path: &std::path::Path) -> std::io::Result<()> {
	Ok(())
}

/// Where a real client is.
struct Target {
	url: String,
	host_dir: PathBuf,
	client_dir: String,
}

impl Target {
	/// The client the environment names for `client`, or `None` when it names none and that is
	/// allowed.
	fn read(client: &str) -> Result<Option<Self>, String> {
		let url = format!("OCTARR_TEST_{client}_URL");

		let Some(url) = variable(&url) else {
			if variable(REQUIRE).is_some() {
				return Err(format!("{url} is not set, and {REQUIRE} is"));
			}

			eprintln!("not run: {url} is not set, so there is no real client to run against");
			return Ok(None);
		};

		Ok(Some(Self {
			url: url.trim_end_matches('/').to_owned(),
			host_dir: required(&format!("OCTARR_TEST_{client}_HOST_DIR"))?.into(),
			client_dir: required(&format!("OCTARR_TEST_{client}_CLIENT_DIR"))?,
		}))
	}
}

/// Brings a real client into the states the suite asks for, through the adapter under test and
/// the files on disk.
struct RealFixture<'a> {
	client: &'a dyn DownloadClient,
	permit: &'a WritePermit,
	target: &'a Target,
	category: Option<&'a str>,
	options: conformance::Options,
	/// A number no other run has, so two runs against one client do not meet.
	run: u64,
	next: AtomicU64,
	/// The file of each transfer that was given one.
	data: Mutex<HashMap<TransferId, PathBuf>>,
	/// What went wrong while a state was made: the suite only hears that it was not made.
	notes: Mutex<Vec<String>>,
}

impl<'a> RealFixture<'a> {
	fn new(
		client: &'a dyn DownloadClient,
		permit: &'a WritePermit,
		target: &'a Target,
		category: Option<&'a str>,
		options: conformance::Options,
	) -> Self {
		let since_epoch = SystemTime::now()
			.duration_since(UNIX_EPOCH)
			.unwrap_or_default();

		Self {
			client,
			permit,
			target,
			category,
			options,
			run: u64::from(since_epoch.subsec_nanos()) ^ since_epoch.as_secs().rotate_left(32),
			next: AtomicU64::new(1),
			data: Mutex::new(HashMap::new()),
			notes: Mutex::new(Vec::new()),
		}
	}

	fn deadline(&self) -> Instant {
		Instant::now() + self.options.call_timeout
	}

	fn note(&self, what: String) {
		lock(&self.notes).push(what);
	}

	fn notes(&self) -> Vec<String> {
		lock(&self.notes).clone()
	}

	/// The start of the name of every transfer of this run.
	fn prefix(&self) -> String {
		format!("octarr-conformance-{:016x}", self.run)
	}

	/// A torrent no client has seen.
	fn new_torrent(&self) -> TestTorrent {
		let number = self.next.fetch_add(1, Ordering::Relaxed);
		let name = format!("{}-{number}.bin", self.prefix());
		let seed = self
			.run
			.wrapping_add(number.wrapping_mul(0x9E37_79B9_7F4A_7C15));

		torrent::torrent(&name, &torrent::noise(seed, FILE_SIZE))
	}

	/// Adds a new torrent, with its file where the client looks when `with_data`.
	async fn add(&self, with_data: bool, paused: bool) -> Option<TransferId> {
		let torrent = self.new_torrent();
		let id = TransferId::new(torrent.hash.clone());

		if with_data {
			let path = self.target.host_dir.join(&torrent.name);

			if let Err(error) = std::fs::write(&path, &torrent.data).and_then(|()| open(&path)) {
				self.note(format!("{} could not be written: {error}", path.display()));
				return None;
			}

			lock(&self.data).insert(id.clone(), path);
		}

		let options = AddOptions {
			category: None,
			save_path: Some(self.target.client_dir.clone()),
			paused: Some(paused),
		};

		match self
			.client
			.add_torrent_file(self.permit, &torrent.file, &options, self.deadline())
			.await
		{
			// A client that names the torrent it added has to name this one
			Ok(Added { id: Some(named) }) if named != id => {
				self.note(format!("added {id} and the client called it {named}"));
				None
			}
			Ok(_) => Some(id),
			Err(error) => {
				self.note(format!("{} could not be added: {error}", torrent.name));
				None
			}
		}
	}

	/// Waits until the transfer `id` reads as `wanted`. When `check` is set, a transfer that reads
	/// as paused is told once to check its data: qBittorrent does not look at the files of a
	/// torrent that was added stopped until it is asked to.
	async fn until(
		&self,
		id: TransferId,
		wanted: TransferState,
		check: bool,
	) -> Option<TransferId> {
		let give_up = Instant::now() + self.options.settle;
		let mut asked = !check;
		let mut seen = "it was never listed".to_owned();

		loop {
			match self.client.list(self.deadline()).await {
				Ok(list) => {
					if let Some(found) = list.iter().find(|transfer| transfer.id == id) {
						if found.state == wanted {
							return Some(id);
						}

						seen = format!("it is {:?} ({})", found.state, found.raw_state);

						if !asked && found.state == TransferState::Paused {
							asked = true;

							if let Err(error) =
								self.client.recheck(self.permit, &id, self.deadline()).await
							{
								self.note(format!("{id} could not be checked: {error}"));
							}
						}
					}
				}
				Err(error) => seen = format!("the list failed: {error}"),
			}

			if Instant::now() >= give_up {
				self.note(format!("{id} never read as {wanted:?}: {seen}"));
				return None;
			}

			sleep(self.options.poll).await;
		}
	}

	async fn make(&self, state: TransferState) -> Option<TransferId> {
		match state {
			// Started, with nothing on disk and nobody to download from
			TransferState::Stalled => {
				let id = self.add(false, false).await?;

				self.until(id, TransferState::Stalled, false).await
			}
			TransferState::Paused => {
				let id = self.add(false, true).await?;

				self.until(id, TransferState::Paused, false).await
			}
			// Stopped, with all of its data on disk once the client has checked it
			TransferState::Completed => {
				let id = self.add(true, true).await?;

				self.until(id, TransferState::Completed, true).await
			}
			TransferState::Seeding => {
				let id = self.add(true, true).await?;
				let id = self.until(id, TransferState::Completed, true).await?;

				if let Err(error) = self.client.resume(self.permit, &id, self.deadline()).await {
					self.note(format!("{id} could not be started: {error}"));
					return None;
				}

				self.until(id, TransferState::Seeding, false).await
			}
			// A link to a torrent nobody has: its metadata never arrives
			TransferState::Metadata => {
				let magnet = self.magnet()?;
				let options = AddOptions {
					paused: Some(false),
					..AddOptions::default()
				};
				let hash = magnet
					.split(['?', '&'])
					.find_map(|parameter| parameter.strip_prefix("xt=urn:btih:"))?;
				let id = TransferId::new(hash);

				if let Err(error) = self
					.client
					.add_magnet(self.permit, &magnet, &options, self.deadline())
					.await
				{
					self.note(format!("the magnet link could not be added: {error}"));
					return None;
				}

				self.until(id, TransferState::Metadata, false).await
			}
			// The states the scope of the run leaves out
			TransferState::Queued
			| TransferState::Downloading
			| TransferState::Checking
			| TransferState::Moving
			| TransferState::Error
			| TransferState::MissingFiles
			| TransferState::Unknown => None,
		}
	}

	/// Removes what this run added, with its data. Each transfer is named for the run, so nothing
	/// else the client holds is touched.
	async fn clean_up(&self) {
		let Ok(list) = self.client.list(self.deadline()).await else {
			return;
		};
		let prefix = self.prefix();

		for transfer in list {
			if transfer.name.starts_with(&prefix) {
				let _ = self
					.client
					.remove_with_data(self.permit, &transfer.id, self.deadline())
					.await;
			}
		}

		for path in lock(&self.data).values() {
			let _ = std::fs::remove_file(path);
		}
	}
}

impl Fixture for RealFixture<'_> {
	fn transfer_in(&self, state: TransferState) -> BoxFuture<'_, Option<TransferId>> {
		Box::pin(self.make(state))
	}

	fn absent_id(&self) -> TransferId {
		let never_added = format!("{} was never added", self.prefix());

		TransferId::new(torrent::hex(&torrent::sha1(never_added.as_bytes())))
	}

	fn magnet(&self) -> Option<String> {
		let number = self.next.fetch_add(1, Ordering::Relaxed);
		let name = format!("{}-{number}", self.prefix());
		let hash = torrent::hex(&torrent::sha1(name.as_bytes()));

		Some(format!("magnet:?xt=urn:btih:{hash}&dn={name}"))
	}

	fn torrent_file(&self) -> Option<Vec<u8>> {
		Some(self.new_torrent().file)
	}

	fn nzb(&self) -> Option<Vec<u8>> {
		None
	}

	fn category(&self) -> Option<String> {
		self.category.map(str::to_owned)
	}

	fn transfer_with_labels<'a>(&'a self, _category: &'a str) -> BoxFuture<'a, Option<TransferId>> {
		// The trait is all this fixture has, and it puts nothing on a transfer but a category
		Box::pin(async { None })
	}

	fn labels_kept<'a>(&'a self, _id: &'a TransferId) -> BoxFuture<'a, Option<bool>> {
		Box::pin(async { None })
	}

	fn data_kept<'a>(&'a self, id: &'a TransferId) -> BoxFuture<'a, Option<bool>> {
		Box::pin(async move {
			// A transfer that was given no file has no data to keep or to lose
			let path = lock(&self.data).get(id).cloned()?;
			let give_up = Instant::now() + DELETE_GRACE;

			// A client deletes in its own time, so data that is kept is data that is still there
			// when that time has passed
			while path.exists() {
				if Instant::now() >= give_up {
					return Some(true);
				}

				sleep(self.options.poll).await;
			}

			Some(false)
		})
	}

	fn writes_seen(&self) -> Option<u64> {
		// Only the client knows what it was sent
		None
	}
}

/// Runs the suite against the real client behind `client`. The same for every kind of client:
/// nothing here knows which one it is.
async fn run_against(
	client: &dyn DownloadClient,
	target: &Target,
	category: Option<&str>,
) -> Result<(), String> {
	if let Err(error) = std::fs::create_dir_all(&target.host_dir) {
		return Err(format!(
			"{} cannot be made: {error}",
			target.host_dir.display()
		));
	}

	let permit = WritePermit::for_tests();
	let options = conformance::Options::real_client();
	let fixture = RealFixture::new(client, &permit, target, category, options);

	let report = conformance::run(client, &fixture, &permit, options).await;
	fixture.clean_up().await;

	let notes = fixture.notes().join("\n");
	eprintln!("{} against a real client:\n{report}{notes}", client.id());

	if !report.failures().is_empty() {
		return Err(format!("the suite failed:\n{report}{notes}"));
	}

	// A check that is part of the run and did not run is a failure too: the fixture could not
	// make a state a real client reaches
	let skipped: Vec<&str> = report.skipped().iter().map(|check| check.name).collect();

	if skipped != Scope::RealClient.left_out() {
		return Err(format!(
			"a check that is part of the run was skipped:\n{report}{notes}"
		));
	}

	Ok(())
}

/// One request to a client outside its adapter, to set the client up for the run. `Ok` is the
/// status and the response's headers and body.
async fn raw(
	request: reqwest::RequestBuilder,
) -> Result<(u16, reqwest::header::HeaderMap, String), String> {
	let response = request
		.send()
		.await
		.map_err(|error| format!("the client could not be set up: {}", error.without_url()))?;
	let status = response.status().as_u16();
	let headers = response.headers().clone();
	let body = response.text().await.unwrap_or_default();

	Ok((status, headers, body))
}

/// Switches qBittorrent's queue on with room for every transfer of the run, so the queue can be
/// reordered and holds nothing back, switches off what would stop a seeding transfer, keep an
/// unfinished one elsewhere or look for peers, and makes the category of the run.
async fn prepare_qbittorrent(url: &str, key: &str) -> Result<(), String> {
	let http = reqwest::Client::new();
	let preferences = json!({
		"queueing_enabled": true,
		"max_active_downloads": 1000,
		"max_active_uploads": 1000,
		"max_active_torrents": 1000,
		"dont_count_slow_torrents": false,
		"max_ratio_enabled": false,
		"max_seeding_time_enabled": false,
		// A torrent is looked for where it is saved, not in a directory for unfinished ones
		"temp_path_enabled": false,
		"auto_tmm_enabled": false,
		"add_stopped_enabled": false,
		"dht": false,
		"pex": false,
		"lsd": false,
	});
	let (status, _, body) = raw(http
		.post(format!("{url}/api/v2/app/setPreferences"))
		.bearer_auth(key)
		.form(&[("json", preferences.to_string())]))
	.await?;

	if !(200..300).contains(&status) {
		return Err(format!("the preferences were refused: {status} {body}"));
	}

	let (status, _, body) = raw(http
		.post(format!("{url}/api/v2/torrents/createCategory"))
		.bearer_auth(key)
		.form(&[("category", CATEGORY), ("savePath", "")]))
	.await?;

	// 409 is a category that is there already, from an earlier run
	if !(200..300).contains(&status) && status != 409 {
		return Err(format!("the category was refused: {status} {body}"));
	}

	Ok(())
}

/// Switches Transmission's queues off, so every transfer of the run starts, and switches off
/// what would stop a seeding transfer, keep an unfinished one elsewhere, or look for peers.
async fn prepare_transmission(url: &str, login: Option<&(String, String)>) -> Result<(), String> {
	let http = reqwest::Client::new();
	let body = json!({
		"jsonrpc": "2.0",
		"method": "session_set",
		"params": {
			"download_queue_enabled": false,
			"seed_queue_enabled": false,
			"incomplete_dir_enabled": false,
			"seed_ratio_limited": false,
			"idle_seeding_limit_enabled": false,
			"dht_enabled": false,
			"pex_enabled": false,
			"lpd_enabled": false,
		},
		"id": 1,
	})
	.to_string();
	let request = |session: Option<&str>| {
		let mut request = http
			.post(format!("{url}/transmission/rpc"))
			.header("content-type", "application/json")
			.body(body.clone());

		if let Some((user, password)) = login {
			request = request.basic_auth(user, Some(password));
		}

		if let Some(session) = session {
			request = request.header("x-transmission-session-id", session);
		}

		request
	};
	// The first request is answered 409 with the session id the second one needs
	let (_, headers, _) = raw(request(None)).await?;
	let session = headers
		.get("x-transmission-session-id")
		.and_then(|id| id.to_str().ok())
		.ok_or("the daemon named no session id")?;
	let (status, _, answer) = raw(request(Some(session))).await?;

	if status != 200 || answer.contains("\"error\"") {
		return Err(format!("the session was not set: {status} {answer}"));
	}

	Ok(())
}

#[tokio::test]
#[ignore = "needs a real qBittorrent: see the environment variables at the top of this file"]
async fn qbittorrent_passes_the_conformance_suite_against_a_real_client() -> Result<(), String> {
	let Some(target) = Target::read("QBITTORRENT")? else {
		return Ok(());
	};
	let key = required("OCTARR_TEST_QBITTORRENT_API_KEY")?;
	prepare_qbittorrent(&target.url, &key).await?;
	let connector = Connector::new().map_err(|error| error.to_string())?;
	let settings =
		QBittorrent::settings(&target.url, Secret::new(key)).map_err(|error| error.to_string())?;
	let options = qbittorrent::Options {
		transfers_ttl: Duration::ZERO,
		..qbittorrent::Options::default()
	};
	let client = QBittorrent::new(&connector, "real", settings, options);

	run_against(&client, &target, Some(CATEGORY)).await
}

#[tokio::test]
#[ignore = "needs a real Transmission: see the environment variables at the top of this file"]
async fn transmission_passes_the_conformance_suite_against_a_real_client() -> Result<(), String> {
	let Some(target) = Target::read("TRANSMISSION")? else {
		return Ok(());
	};
	let login = variable("OCTARR_TEST_TRANSMISSION_USER")
		.zip(variable("OCTARR_TEST_TRANSMISSION_PASSWORD"));
	prepare_transmission(&target.url, login.as_ref()).await?;
	let connector = Connector::new().map_err(|error| error.to_string())?;
	let settings = Transmission::settings(
		&target.url,
		login
			.as_ref()
			.map(|(user, password)| (user.as_str(), Secret::new(password.clone()))),
	)
	.map_err(|error| error.to_string())?;
	let options = transmission::Options {
		transfers_ttl: Duration::ZERO,
		// The port test asks a service on the internet, which a test has no business with
		port_test_ttl: None,
		..transmission::Options::default()
	};
	let client = Transmission::new(&connector, "real", settings, options);

	run_against(&client, &target, Some(CATEGORY)).await
}
