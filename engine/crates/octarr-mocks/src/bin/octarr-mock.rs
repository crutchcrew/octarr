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
//! `radarr` and `prowlarr` entries work the same way, with a `RadarrState` and a `ProwlarrState`.
//!
//! `seerr` and `jellyfin` entries work the same way, with a `SeerrState` and a `JellyfinState`.

use std::io::Write;
use std::net::SocketAddr;
use std::process::ExitCode;

use octarr_mocks::jellyfin::{self, JellyfinState};
use octarr_mocks::prowlarr::{self, ProwlarrState};
use octarr_mocks::qbittorrent::{self, QBittorrentState};
use octarr_mocks::radarr::{self, RadarrState};
use octarr_mocks::seerr::{self, SeerrState};
use octarr_mocks::sonarr::{self, SonarrState};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry<S> {
	listen: SocketAddr,
	#[serde(default)]
	api_key: String,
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
			let mut state = entry
				.state
				.unwrap_or_else(|| SonarrState::example(&entry.api_key));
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

	Ok(())
}
