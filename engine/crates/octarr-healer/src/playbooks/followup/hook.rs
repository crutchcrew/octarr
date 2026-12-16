//! The import hook: one `POST` per import to the address the owner set, so a tool beside the
//! stack, such as a subtitle extractor, hears of the new file at once instead of at its next pass
//! over the whole library.
//!
//! The body is [`ImportHookEvent`]: the path, the item and the time, nothing else. Each import has
//! an id of its own, sent as `Idempotency-Key` on every try, so a listener that heard it once can
//! drop a repeat. The hook is not one of the configured apps and changes nothing in one, so it
//! takes no write permit; it is the owner's own listener. Its host is resolved before each post
//! and the post goes to the addresses checked, never to a link-local or metadata address. It
//! follows no redirect, waits a few seconds at most, and a failure is recorded and logged without
//! the address or anything the listener answered.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Duration;

use octarr_core::log;
use sha2::{Digest as _, Sha256};

use super::settings::{HookTarget, allowed_address};
use crate::outcomes::ImportHookEvent;

/// The header the import's id goes in.
pub const EVENT_HEADER: &str = "idempotency-key";

/// The id of the import of file `file_id` for `owner` of `app`: the same on every try.
#[must_use]
pub fn event_id(app: &str, kind: &str, owner: u64, file_id: u64) -> String {
	let digest = Sha256::digest(format!("{app}\0{kind}\0{owner}\0{file_id}").as_bytes());
	digest.iter().take(16).fold(String::new(), |mut id, byte| {
		let _ = write!(id, "{byte:02x}");
		id
	})
}

/// How long one post may take.
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(10);

/// What became of one post, as it is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookStatus {
	Sent,
	/// The listener answered with an error status.
	Refused(u16),
	/// No answer: no connection, a timeout, a redirect.
	Failed,
	/// The host resolved to an address the hook never posts to.
	Forbidden,
	/// No hook is set.
	Off,
}

impl HookStatus {
	/// The word it is stored under.
	#[must_use]
	pub fn as_word(self) -> String {
		match self {
			Self::Sent => "sent".to_owned(),
			Self::Refused(code) => format!("refused {code}"),
			Self::Failed => "failed".to_owned(),
			Self::Forbidden => "forbidden".to_owned(),
			Self::Off => "off".to_owned(),
		}
	}
}

/// How every post goes out: no redirect, no proxy from the environment, a bounded wait, and only
/// to the addresses its host was checked at.
#[derive(Debug, Clone, Default)]
pub struct HookClient;

/// The addresses `target` posts to, each allowed. `None` when its host does not resolve, and
/// `Some(Err)` when it resolves to one the hook never posts to.
async fn addresses(target: &HookTarget) -> Option<Result<Vec<SocketAddr>, ()>> {
	let port = target.url.port_or_known_default()?;
	let found: Vec<SocketAddr> = match target.url.host()? {
		url::Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
		url::Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
		url::Host::Domain(name) => tokio::net::lookup_host((name, port)).await.ok()?.collect(),
	};
	if found.is_empty() {
		return None;
	}

	Some(
		if found.iter().all(|address| allowed_address(address.ip())) {
			Ok(found)
		} else {
			Err(())
		},
	)
}

impl HookClient {
	/// Posts `event`, the import `id`, to `target`.
	pub async fn post(
		&self,
		target: Option<&HookTarget>,
		event: &ImportHookEvent,
		id: &str,
	) -> HookStatus {
		let Some(target) = target else {
			return HookStatus::Off;
		};
		let addresses = match addresses(target).await {
			None => {
				log::warn(format_args!(
					"healer: the import hook's host does not resolve"
				));
				return HookStatus::Failed;
			}
			Some(Err(())) => {
				log::warn(format_args!(
					"healer: the import hook's host resolves to a link-local, multicast or \
					 metadata address; nothing is posted"
				));
				return HookStatus::Forbidden;
			}
			Some(Ok(addresses)) => addresses,
		};
		let mut builder = reqwest::Client::builder()
			.redirect(reqwest::redirect::Policy::none())
			.no_proxy()
			.timeout(HOOK_TIMEOUT)
			.connect_timeout(HOOK_TIMEOUT);
		if let Some(url::Host::Domain(name)) = target.url.host() {
			builder = builder.resolve_to_addrs(name, &addresses);
		}
		let Ok(client) = builder.build() else {
			log::warn(format_args!("healer: the import hook's client can't start"));
			return HookStatus::Failed;
		};
		let Ok(body) = serde_json::to_vec(event) else {
			return HookStatus::Failed;
		};
		let mut request = client
			.post(target.url.clone())
			.header(reqwest::header::CONTENT_TYPE, "application/json")
			.header(EVENT_HEADER, id)
			.body(body);

		if let Some(token) = target.token.as_ref() {
			request = request.bearer_auth(token.expose());
		}

		match request.send().await {
			Ok(response) if response.status().is_success() => HookStatus::Sent,
			Ok(response) => {
				let code = response.status().as_u16();
				log::warn(format_args!(
					"healer: the import hook answered {code} for an import"
				));
				HookStatus::Refused(code)
			}
			Err(_) => {
				log::warn(format_args!("healer: the import hook could not be reached"));
				HookStatus::Failed
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use std::sync::{Arc, Mutex, PoisonError};

	use axum::Router;
	use axum::http::{HeaderMap, StatusCode};
	use axum::routing::post;

	use super::*;
	use crate::outcomes::import_hook_event;
	use crate::playbooks::followup::settings::hook_url;
	use crate::state::{ItemKey, Timestamp};

	type Seen = Arc<Mutex<Vec<(Option<String>, Option<String>, serde_json::Value)>>>;

	async fn listener(status: StatusCode) -> Result<(String, Seen), Box<dyn std::error::Error>> {
		let seen: Seen = Arc::default();
		let kept = Arc::clone(&seen);
		let app = Router::new().route(
			"/imported",
			post(move |headers: HeaderMap, body: String| {
				let kept = Arc::clone(&kept);
				async move {
					let auth = headers
						.get("authorization")
						.and_then(|value| value.to_str().ok())
						.map(str::to_owned);
					let id = headers
						.get(EVENT_HEADER)
						.and_then(|value| value.to_str().ok())
						.map(str::to_owned);
					let body = serde_json::from_str(&body).unwrap_or_default();
					kept.lock()
						.unwrap_or_else(PoisonError::into_inner)
						.push((auth, id, body));
					status
				}
			}),
		);
		let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
		let address = socket.local_addr()?;
		tokio::spawn(async move { axum::serve(socket, app).await });

		Ok((format!("http://{address}/imported"), seen))
	}

	fn event() -> Result<ImportHookEvent, Box<dyn std::error::Error>> {
		Ok(import_hook_event(
			ItemKey::Episode {
				series: 4,
				episode: 40,
			},
			"/tv/Lantern Bay/Season 01/Lantern.Bay.S01E02.mkv",
			false,
			Timestamp::from_unix_seconds(1_900_000_000),
		)?)
	}

	#[tokio::test]
	async fn an_import_is_posted_with_its_path_and_the_token()
	-> Result<(), Box<dyn std::error::Error>> {
		let (url, seen) = listener(StatusCode::NO_CONTENT).await?;
		let target = HookTarget {
			url: hook_url(&url)?,
			token: Some(octarr_core::config::Secret::new("hook-token".to_owned())),
		};

		let id = event_id("sonarr", "episode", 40, 7);
		let status = HookClient.post(Some(&target), &event()?, &id).await;

		assert_eq!(status, HookStatus::Sent);
		let seen = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
		assert_eq!(seen.len(), 1);
		assert_eq!(seen[0].0.as_deref(), Some("Bearer hook-token"));
		assert_eq!(seen[0].1.as_deref(), Some(id.as_str()));
		assert_eq!(
			seen[0].2["path"],
			"/tv/Lantern Bay/Season 01/Lantern.Bay.S01E02.mkv"
		);
		assert_eq!(seen[0].2["event"], "imported");
		Ok(())
	}

	#[tokio::test]
	async fn a_refusal_or_no_listener_is_recorded_and_nothing_else()
	-> Result<(), Box<dyn std::error::Error>> {
		let (url, _) = listener(StatusCode::INTERNAL_SERVER_ERROR).await?;
		let refusing = HookTarget {
			url: hook_url(&url)?,
			token: None,
		};
		let nobody = HookTarget {
			url: hook_url("http://127.0.0.1:9/imported")?,
			token: None,
		};
		let client = HookClient;

		assert_eq!(
			client.post(Some(&refusing), &event()?, "one").await,
			HookStatus::Refused(500)
		);
		assert_eq!(
			client.post(Some(&nobody), &event()?, "one").await,
			HookStatus::Failed
		);
		assert_eq!(client.post(None, &event()?, "one").await, HookStatus::Off);
		Ok(())
	}

	#[test]
	fn an_import_keeps_its_id_and_another_import_has_another() {
		assert_eq!(
			event_id("sonarr", "episode", 40, 7),
			event_id("sonarr", "episode", 40, 7)
		);
		assert_ne!(
			event_id("sonarr", "episode", 40, 7),
			event_id("sonarr", "episode", 40, 8)
		);
		assert_eq!(event_id("sonarr", "episode", 40, 7).len(), 32);
	}
}
