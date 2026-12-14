//! The steps of a boot, each one a function `main` calls in order.

use std::fmt::Write as _;
use std::sync::Arc;

use octarr_core::auth::{self, Auth, Cost, DevServer, SetupCode, TokenMetrics};
use octarr_core::config::{Config, Http, Secret};
use octarr_core::db::Database;
use octarr_core::events::{self, Events, StreamMetrics, Streams};
use octarr_core::log;
use octarr_core::metrics::{RegisterError, Registry};
use octarr_core::proxy::Upstream;
use octarr_core::server::{self, FrontDoor, HttpMetrics, Listening, PageRedirect, ReadyCheck};
use octarr_core::supervisor::{Outcome, Stop, Supervisor, WebMetrics, WebStatus, Withheld};
use tokio::net::TcpListener;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::shutdown::{DRAIN_REQUESTS, STOP_WEB};

/// The version the binary reports: the workspace's.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The signals that stop the engine, SIGTERM and SIGINT, heard from the first step on so one that
/// arrives during the boot is not lost. SIGHUP is heard from then on too, and reloads the app
/// configuration ([`Signals::hangups`]): left alone, it would end the engine at once and leave the
/// web process running without it.
pub struct Signals {
	terminate: Signal,
	interrupt: Signal,
	hangup: Option<Signal>,
}

impl Signals {
	pub fn install() -> Result<Self, String> {
		let install =
			|kind| signal(kind).map_err(|error| format!("cannot install signal handlers: {error}"));

		Ok(Self {
			terminate: install(SignalKind::terminate())?,
			interrupt: install(SignalKind::interrupt())?,
			hangup: Some(install(SignalKind::hangup())?),
		})
	}

	/// The next stopping signal's name.
	pub async fn next(&mut self) -> &'static str {
		tokio::select! {
			_ = self.terminate.recv() => "SIGTERM",
			_ = self.interrupt.recv() => "SIGINT",
		}
	}

	/// The SIGHUPs, for the reload. Once taken they no longer reach [`Signals`], which never
	/// stops on one.
	pub fn hangups(&mut self) -> Option<Signal> {
		self.hangup.take()
	}
}

/// The series every part of the engine shares, and the engine's own.
pub struct Metrics {
	pub registry: Registry,
	pub http: HttpMetrics,
	pub web: WebMetrics,
	pub streams: StreamMetrics,
	pub tokens: TokenMetrics,
}

pub fn metrics() -> Result<Metrics, RegisterError> {
	let registry = Registry::new();

	registry
		.gauge(
			"octarr_build_info",
			"The running build; the value is always 1",
			["version"],
		)?
		.set([VERSION], 1.0);

	Ok(Metrics {
		http: HttpMetrics::register(&registry)?,
		web: WebMetrics::register(&registry)?,
		streams: StreamMetrics::register(&registry)?,
		tokens: TokenMetrics::register(&registry)?,
		registry,
	})
}

/// Listens on the first address the host resolves to that can be bound (`localhost` may resolve
/// to `::1` on a machine without IPv6, then `127.0.0.1` works).
pub async fn listen(http: &Http) -> Result<TcpListener, String> {
	TcpListener::bind((http.host.as_str(), http.port))
		.await
		.map_err(|error| format!("cannot listen on {}:{}: {error}", http.host, http.port))
}

/// The secret of this boot: 32 random bytes as hex. The web process gets it in its environment
/// and refuses every request that doesn't carry it, so only this engine can reach it.
pub fn secret() -> Result<Secret, String> {
	let mut bytes = [0_u8; 32];
	getrandom::fill(&mut bytes)
		.map_err(|error| format!("no randomness for the secret: {error}"))?;

	Ok(Secret::new(bytes.iter().fold(
		String::with_capacity(64),
		|mut text, byte| {
			// Writing to a String cannot fail
			let _ = write!(text, "{byte:02x}");
			text
		},
	)))
}

/// The event bus, its version starting above every earlier boot's ([`events::boot_version`]),
/// then accounts, sessions, passkeys and API tokens over the database, and the gate that asks
/// them who a request is from. The bus goes with them ([`Auth::events`]): sign-in is its first
/// publisher. While no account exists, the setup code goes to the log, on a line that starts with
/// `[setup] `, unless whoever set `OCTARR_SETUP_TOKEN` already knows it.
pub async fn auth(
	config: &Config,
	db: &Database,
	secret: &Secret,
	metrics: &Metrics,
) -> Result<Auth, String> {
	let events = events::boot_version(db)
		.await
		.map(Events::new)
		.map_err(|error| format!("cannot count this boot for the event bus: {error}"))?;
	let setup_code = SetupCode::new(config.accounts.setup_token.as_ref())
		.map_err(|error| format!("no randomness for the setup code: {error}"))?;
	let auth = Auth::new(
		db.clone(),
		auth::Options {
			public_origin: config.http.public_origin.clone(),
			trust_proxy: config.http.trust_proxy.clone(),
			secret: secret.clone(),
			setup_code,
			cost: Cost::default(),
			web_dev: config.web.dev.then(|| {
				DevServer::new(
					config.web.dir.clone(),
					config.storage.database_path.clone(),
					config.storage.backup_dir.clone(),
				)
			}),
			events,
			token_metrics: metrics.tokens.clone(),
		},
	)
	.await
	.map_err(|error| format!("cannot start sign-in: {error}"))?;

	let has_account = auth
		.has_account()
		.await
		.map_err(|error| format!("cannot read the accounts: {error}"))?;

	if !has_account && !auth.setup_code().is_configured() {
		log::tagged(
			"setup",
			format_args!(
				"No account yet. Open /setup and enter this code: {}",
				auth.setup_code().expose()
			),
		);
	}

	Ok(auth)
}

/// The web process under its supervisor.
pub struct Web {
	pub upstream: Upstream,
	pub status: watch::Receiver<WebStatus>,
	pub stop: watch::Sender<Stop>,
	pub supervised: JoinHandle<Outcome>,
}

/// Starts the web process. `withheld` names the variables of the engine's environment it is not
/// given beside the fixed ones: those the app credentials are read from.
pub fn start_web(config: &Config, secret: &Secret, metrics: WebMetrics, withheld: Withheld) -> Web {
	let upstream = Upstream::new(config.web.port, secret.clone());
	let (supervisor, status) = Supervisor::new(config, secret, upstream.clone(), metrics, STOP_WEB);
	let supervisor = supervisor.withholding(withheld);
	let (stop, stopping) = watch::channel(Stop::Running);

	Web {
		upstream,
		status,
		stop,
		supervised: tokio::spawn(supervisor.run(stopping)),
	}
}

/// The public listener at work.
pub struct Serving {
	/// Says when to stop accepting and start the drain, and when to close what is still open.
	pub told: watch::Sender<Listening>,
	/// Ends once every connection has.
	pub served: JoinHandle<()>,
}

/// Starts answering. `services` are the routes of everything the engine answers itself beside
/// its own and those of sign-in: the services' APIs and the head's, and `checks` what `/readyz` waits for
/// beside the web process. `pages` says where a page of a service that is off leads instead.
#[expect(
	clippy::too_many_arguments,
	reason = "each is one part the boot made, handed over once"
)]
pub fn serve(
	listener: TcpListener,
	config: Arc<Config>,
	metrics: Metrics,
	auth: Auth,
	web: &Web,
	services: axum::Router,
	checks: Vec<ReadyCheck>,
	pages: Option<PageRedirect>,
) -> Serving {
	let streams = Streams::new(
		auth.events().clone(),
		auth.clone(),
		metrics.streams,
		config.events.max_streams,
	);
	let door = Arc::new(FrontDoor {
		config,
		auth,
		upstream: web.upstream.clone(),
		registry: metrics.registry,
		web: web.status.clone(),
		checks,
		streams,
		pages,
	});
	let (told, telling) = watch::channel(Listening::Open);

	// An event stream never ends on its own, so it would hold the drain open for its whole time:
	// every one ends the moment the drain starts, and the pages open theirs on the next engine
	let mut draining = told.subscribe();
	let events = door.streams.events().clone();
	tokio::spawn(async move {
		let _ = draining.wait_for(|told| *told != Listening::Open).await;
		events.close();
	});

	Serving {
		told,
		served: tokio::spawn(server::serve(
			listener,
			server::router(door, services),
			metrics.http,
			telling,
			DRAIN_REQUESTS,
		)),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_secret_is_64_hex_digits_and_new_every_time() {
		let first = secret().unwrap_or_else(|e| panic!("{e}"));
		let second = secret().unwrap_or_else(|e| panic!("{e}"));

		assert_eq!(first.expose().len(), 64);
		assert!(first.expose().bytes().all(|byte| byte.is_ascii_hexdigit()));
		assert_ne!(first, second);
	}

	#[test]
	fn the_build_is_among_the_metrics() {
		let metrics = metrics().unwrap_or_else(|e| panic!("{e}"));
		let rendered = metrics.registry.render();

		assert!(
			rendered.contains(&format!("octarr_build_info{{version=\"{VERSION}\"}} 1\n")),
			"{rendered}"
		);
		assert!(rendered.contains("octarr_web_up 0\n"), "{rendered}");
		assert!(
			rendered.contains("octarr_web_restarts_total 0\n"),
			"{rendered}"
		);
	}
}
