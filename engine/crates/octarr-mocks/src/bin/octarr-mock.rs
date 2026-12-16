//! Serves the mock apps standalone, for end-to-end tests.
//!
//! ```sh
//! octarr-mock mocks.json
//! ```
//!
//! The file names the mocks to start, where each listens and, if the examples will not do, what
//! each serves:
//!
//! ```json
//! {
//!   "sonarr": { "listen": "127.0.0.1:18989", "apiKey": "example-key" },
//!   "qbittorrent": { "listen": "127.0.0.1:18080", "apiKey": "example-key", "state": { "torrents": [] } }
//! }
//! ```
//!
//! A `state` has the shape of `SonarrState` or `QBittorrentState`. Without one the mock serves
//! that type's `example`. Port 0 picks a free port. Once every mock listens, one line per mock
//! goes to standard output, `<name> <base URL>`, and the process serves until it is killed.
//!
//! A `sonarr` entry with `"overdue": true` and no `state` serves `SonarrState::overdue`: the
//! example, and one more show with an episode overdue for a search.
//!
//! `radarr` and `prowlarr` entries work the same way, with a `RadarrState` and a `ProwlarrState`.
//!
//! `seerr` and `jellyfin` entries work the same way, with a `SeerrState` and a `JellyfinState`.
//!
//! So do `bazarr` and `gluetun` entries, with a `BazarrState` and a `GluetunState`. A `gluetun`
//! without an `apiKey` takes every request, as one whose authentication is `none`. A
//! `flaresolverr` entry has no key, and its state is a `FlareSolverrState`. For `ntfy` the
//! `apiKey` is an access token, and an entry without one keeps the `authorization` of its
//! `NtfyState`, which is empty in the example: anyone may publish.
//!
//! A `transmission` entry takes `username` and `password` in the place of `apiKey`, and its
//! `state` has the shape of `TransmissionState`.

use std::io::Write;
use std::net::SocketAddr;
use std::process::ExitCode;

use octarr_mocks::jellyfin::{self, JellyfinState};
use octarr_mocks::prowlarr::{self, ProwlarrState};
use octarr_mocks::qbittorrent::{self, QBittorrentState};
use octarr_mocks::radarr::{self, RadarrState};
use octarr_mocks::seerr::{self, SeerrState};
use octarr_mocks::sonarr::{self, SonarrState};
use octarr_mocks::transmission::{self, MockTransmission, TransmissionState};
use serde::Deserialize;

use octarr_mocks::bazarr::{self, BazarrState, MockBazarr};
use octarr_mocks::flaresolverr::{self, FlareSolverrState, MockFlareSolverr};
use octarr_mocks::gluetun::{self, GluetunState, MockGluetun};
use octarr_mocks::ntfy::{self, MockNtfy, NtfyState};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry<S> {
	listen: SocketAddr,
	#[serde(default)]
	api_key: String,
	state: Option<S>,
	/// For a `sonarr`: serve the example with an overdue episode.
	#[serde(default)]
	overdue: bool,
}

/// An entry for an app that takes a user and a password.
#[derive(Deserialize)]
struct Login<S> {
	listen: SocketAddr,
	#[serde(default)]
	username: String,
	#[serde(default)]
	password: String,
	state: Option<S>,
}

#[derive(Deserialize)]
struct File {
	sonarr: Option<Entry<SonarrState>>,
	qbittorrent: Option<Entry<QBittorrentState>>,
	radarr: Option<Entry<RadarrState>>,
	prowlarr: Option<Entry<ProwlarrState>>,
	seerr: Option<Entry<SeerrState>>,
	jellyfin: Option<Entry<JellyfinState>>,
	bazarr: Option<Entry<BazarrState>>,
	flaresolverr: Option<Entry<FlareSolverrState>>,
	gluetun: Option<Entry<GluetunState>>,
	ntfy: Option<Entry<NtfyState>>,
	transmission: Option<Login<TransmissionState>>,
}

/// What a `sonarr` entry serves: its `state`, or the example, with an overdue episode if asked.
fn sonarr_state(entry: &Entry<SonarrState>) -> SonarrState {
	match &entry.state {
		Some(state) => state.clone(),
		None if entry.overdue => SonarrState::overdue(&entry.api_key),
		None => SonarrState::example(&entry.api_key),
	}
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
	match serve().await {
		Ok(()) => ExitCode::SUCCESS,
		Err(error) => {
			eprintln!("octarr-mock: {error}");
			ExitCode::FAILURE
		}
	}
}

async fn serve() -> Result<(), Box<dyn std::error::Error>> {
	let path = std::env::args()
		.nth(1)
		.ok_or("usage: octarr-mock <file.json>")?;
	let file: File = serde_json::from_slice(&std::fs::read(&path)?)?;
	let mut lines = Vec::new();

	// The handles are kept until the end: dropping one stops its server
	let sonarr = match file.sonarr {
		Some(entry) => {
			let mut state = sonarr_state(&entry);
			state.api_key = entry.api_key;
			let mock = sonarr::start_on(entry.listen, state).await?;
			lines.push(format!("sonarr {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let qbittorrent = match file.qbittorrent {
		Some(entry) => {
			let mut state = entry
				.state
				.unwrap_or_else(|| QBittorrentState::example(&entry.api_key));
			state.api_key = entry.api_key;
			let mock = qbittorrent::start_on(entry.listen, state).await?;
			lines.push(format!("qbittorrent {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let radarr = match file.radarr {
		Some(entry) => {
			let mut state = entry
				.state
				.unwrap_or_else(|| RadarrState::example(&entry.api_key));
			state.api_key = entry.api_key;
			let mock = radarr::start_on(entry.listen, state).await?;
			lines.push(format!("radarr {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let prowlarr = match file.prowlarr {
		Some(entry) => {
			let mut state = entry
				.state
				.unwrap_or_else(|| ProwlarrState::example(&entry.api_key));
			state.api_key = entry.api_key;
			let mock = prowlarr::start_on(entry.listen, state).await?;
			lines.push(format!("prowlarr {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let seerr = match file.seerr {
		Some(entry) => {
			let mut state = entry
				.state
				.unwrap_or_else(|| SeerrState::example(&entry.api_key));
			state.api_key = entry.api_key;
			let mock = seerr::start_on(entry.listen, state).await?;
			lines.push(format!("seerr {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let jellyfin = match file.jellyfin {
		Some(entry) => {
			let mut state = entry
				.state
				.unwrap_or_else(|| JellyfinState::example(&entry.api_key));
			state.api_key = entry.api_key;
			let mock = jellyfin::start_on(entry.listen, state).await?;
			lines.push(format!("jellyfin {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let more = more(
		file.bazarr,
		file.flaresolverr,
		file.gluetun,
		file.ntfy,
		&mut lines,
	)
	.await?;

	let transmission = transmission(file.transmission, &mut lines).await?;

	let mut out = std::io::stdout().lock();

	for line in lines {
		writeln!(out, "{line}")?;
	}

	out.flush()?;
	drop(out);

	std::future::pending::<()>().await;
	drop((sonarr, qbittorrent));
	drop((radarr, prowlarr));
	drop((seerr, jellyfin));
	drop((more, transmission));

	Ok(())
}

/// The handles of the mocks [`more`] starts.
type More = (
	Option<MockBazarr>,
	Option<MockFlareSolverr>,
	Option<MockGluetun>,
	Option<MockNtfy>,
);

/// Starts the mocks of Bazarr, FlareSolverr, gluetun and ntfy that the file names, and adds
/// each one's line to `lines`.
async fn more(
	bazarr: Option<Entry<BazarrState>>,
	flaresolverr: Option<Entry<FlareSolverrState>>,
	gluetun: Option<Entry<GluetunState>>,
	ntfy: Option<Entry<NtfyState>>,
	lines: &mut Vec<String>,
) -> Result<More, Box<dyn std::error::Error>> {
	let bazarr = match bazarr {
		Some(entry) => {
			let mut state = entry
				.state
				.unwrap_or_else(|| BazarrState::example(&entry.api_key));
			state.api_key = entry.api_key;
			let mock = bazarr::start_on(entry.listen, state).await?;
			lines.push(format!("bazarr {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let flaresolverr = match flaresolverr {
		Some(entry) => {
			let state = entry.state.unwrap_or_else(FlareSolverrState::example);
			let mock = flaresolverr::start_on(entry.listen, state).await?;
			lines.push(format!("flaresolverr {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let gluetun = match gluetun {
		Some(entry) => {
			let mut state = entry
				.state
				.unwrap_or_else(|| GluetunState::example(&entry.api_key));
			state.api_key = entry.api_key;
			let mock = gluetun::start_on(entry.listen, state).await?;
			lines.push(format!("gluetun {}", mock.url()));
			Some(mock)
		}
		None => None,
	};
	let ntfy = match ntfy {
		Some(entry) => {
			let mut state = entry
				.state
				.unwrap_or_else(|| NtfyState::example(&entry.api_key));

			// A state can ask for a user and a password instead, which no `apiKey` can say
			if !entry.api_key.is_empty() {
				state.authorization = format!("Bearer {}", entry.api_key);
			}

			let mock = ntfy::start_on(entry.listen, state).await?;
			lines.push(format!("ntfy {}", mock.url()));
			Some(mock)
		}
		None => None,
	};

	Ok((bazarr, flaresolverr, gluetun, ntfy))
}

/// Starts the mock of Transmission if the file names one, and adds its line to `lines`.
async fn transmission(
	entry: Option<Login<TransmissionState>>,
	lines: &mut Vec<String>,
) -> Result<Option<MockTransmission>, Box<dyn std::error::Error>> {
	let Some(entry) = entry else {
		return Ok(None);
	};
	let mut state = entry
		.state
		.unwrap_or_else(|| TransmissionState::example(&entry.username, &entry.password));
	state.username = entry.username;
	state.password = entry.password;
	let mock = transmission::start_on(entry.listen, state).await?;
	lines.push(format!("transmission {}", mock.url()));

	Ok(Some(mock))
}
