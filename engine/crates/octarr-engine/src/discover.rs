//! Looking for the apps of a stack where they usually are, for the Apps page to offer.
//!
//! Each kind is asked for at its usual port, on a short list of hosts, with one request no app
//! wants a credential for, and is taken for found only when the answer bears that app's mark.
//! Nothing an app answers leaves this module: only which kind was found at which address. The
//! key of an app found this way is still typed by a person, and the tentacle built with it is
//! what checks the app is the one it looks like.
//!
//! The hosts are the ones the configured apps are on, this machine, the names a compose file
//! gives the apps by habit, and one an admin may name. At most [`MAX_HOSTS`] of them, each asked
//! one small question per kind: a look is a few dozen requests, never a scan.

use std::collections::BTreeSet;
use std::time::Duration;

use octarr_core::apps::Kind;
use tokio::task::JoinSet;

/// The most hosts one look asks.
pub const MAX_HOSTS: usize = 24;

/// How long one host may take to answer one question.
const ANSWER_WITHIN: Duration = Duration::from_millis(1500);

/// The most of an answer that is read to look for the mark.
const MAX_BODY: usize = 64 * 1024;

/// How an answer shows which app sent it.
#[derive(Debug, Clone, Copy)]
enum Mark {
	/// The body holds this text.
	Body(&'static str),
	/// The answer has this header, whatever its status.
	Header(&'static str),
}

/// Where a kind usually listens and what it is asked.
#[derive(Debug, Clone, Copy)]
struct Sign {
	port: u16,
	path: &'static str,
	mark: Mark,
}

/// The sign of each kind. Sonarr, Radarr and Prowlarr answer `/ping` alike: they are told apart
/// by the port alone, which is why only the usual one is asked.
const fn sign(kind: Kind) -> Sign {
	let ping = Mark::Body("\"status\":\"OK\"");

	match kind {
		Kind::Bazarr => Sign {
			port: 6767,
			path: "/",
			mark: Mark::Body("Bazarr"),
		},
		Kind::FlareSolverr => Sign {
			port: 8191,
			path: "/",
			mark: Mark::Body("FlareSolverr"),
		},
		Kind::Gluetun => Sign {
			port: 8000,
			path: "/v1/publicip/ip",
			mark: Mark::Body("\"public_ip\""),
		},
		Kind::Jellyfin => Sign {
			port: 8096,
			path: "/System/Info/Public",
			mark: Mark::Body("Jellyfin"),
		},
		Kind::Ntfy => Sign {
			port: 80,
			path: "/v1/health",
			mark: Mark::Body("\"healthy\""),
		},
		Kind::Prowlarr => Sign {
			port: 9696,
			path: "/ping",
			mark: ping,
		},
		Kind::QBittorrent => Sign {
			port: 8080,
			path: "/",
			mark: Mark::Body("qBittorrent"),
		},
		Kind::Radarr => Sign {
			port: 7878,
			path: "/ping",
			mark: ping,
		},
		Kind::Seerr => Sign {
			port: 5055,
			path: "/api/v1/status",
			mark: Mark::Body("\"commitTag\""),
		},
		Kind::Sonarr => Sign {
			port: 8989,
			path: "/ping",
			mark: ping,
		},
		Kind::Transmission => Sign {
			port: 9091,
			path: "/transmission/rpc",
			mark: Mark::Header("x-transmission-session-id"),
		},
	}
}

/// The port `kind` listens on unless it was moved.
pub const fn usual_port(kind: Kind) -> u16 {
	sign(kind).port
}

/// Whether `host` can be asked: a host name or an IPv4 address, and nothing a URL could be
/// bent with.
pub fn is_host(host: &str) -> bool {
	!host.is_empty()
		&& host.len() <= 253
		&& !host.starts_with(['.', '-'])
		&& !host.ends_with(['.', '-'])
		&& host
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
}

/// The hosts a look asks: `named` first, then the hosts of `configured` addresses, this machine,
/// and the name each kind usually has in a stack. Without repeats, at most [`MAX_HOSTS`].
pub fn hosts<'a>(
	named: Option<&str>,
	configured: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
	let mut seen = BTreeSet::new();
	let known = configured.into_iter().filter_map(|address| {
		url::Url::parse(address)
			.ok()
			.and_then(|url| url.host_str().map(str::to_ascii_lowercase))
	});
	let usual = Kind::ALL
		.iter()
		.map(|kind| kind.as_str().to_owned())
		.chain(["jellyseerr".to_owned(), "overseerr".to_owned()]);

	named
		.map(str::to_ascii_lowercase)
		.into_iter()
		.chain(known)
		.chain(["localhost".to_owned()])
		.chain(usual)
		.filter(|host| is_host(host) && seen.insert(host.clone()))
		.take(MAX_HOSTS)
		.collect()
}

/// An app found, by its kind and where it answered.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Found {
	pub kind: Kind,
	pub url: String,
}

/// Looks for apps.
#[derive(Debug, Clone)]
pub struct Discoverer {
	client: reqwest::Client,
}

impl Discoverer {
	/// # Errors
	///
	/// When the HTTP client cannot be built.
	pub fn new() -> Result<Self, String> {
		reqwest::Client::builder()
			// An answer that sends the question elsewhere is not the app's own
			.redirect(reqwest::redirect::Policy::none())
			.no_proxy()
			.timeout(ANSWER_WITHIN)
			.build()
			.map(|client| Self { client })
			.map_err(|error| format!("cannot build the HTTP client that looks for apps: {error}"))
	}

	/// Asks every one of `hosts` for every kind, at once, and says which answered as themselves.
	pub async fn look(&self, hosts: &[String]) -> Vec<Found> {
		self.look_at(hosts, None).await
	}

	/// The same, asking `port` in place of every kind's usual one when it is given: a test's
	/// server listens where it can.
	async fn look_at(&self, hosts: &[String], port: Option<u16>) -> Vec<Found> {
		let mut asking = JoinSet::new();

		for host in hosts.iter().take(MAX_HOSTS) {
			for kind in Kind::ALL {
				let (client, sign) = (self.client.clone(), sign(kind));
				let url = format!("http://{host}:{}", port.unwrap_or(sign.port));

				asking.spawn(async move {
					answers(&client, &url, sign)
						.await
						.then_some(Found { kind, url })
				});
			}
		}

		let mut found: Vec<Found> = asking.join_all().await.into_iter().flatten().collect();

		found.sort();
		found
	}
}

/// Whether the app at `url` answers `sign`'s question with its mark.
async fn answers(client: &reqwest::Client, url: &str, sign: Sign) -> bool {
	let Ok(mut response) = client.get(format!("{url}{}", sign.path)).send().await else {
		return false;
	};

	match sign.mark {
		Mark::Header(name) => response.headers().contains_key(name),
		Mark::Body(text) => {
			if !response.status().is_success() {
				return false;
			}

			let mut body = Vec::new();

			while body.len() < MAX_BODY {
				match response.chunk().await {
					Ok(Some(chunk)) => body.extend_from_slice(&chunk),
					Ok(None) => break,
					Err(_) => return false,
				}
			}

			body.truncate(MAX_BODY);
			String::from_utf8_lossy(&body).contains(text)
		}
	}
}

#[cfg(test)]
mod tests;
