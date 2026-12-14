//! Runs the web process (`bun src/start.ts`) as a child on a loopback port: starts it with the
//! environment the engine derives for it, waits until it answers, starts it again with a growing
//! pause when it dies, and stops it on shutdown.
//!
//! The child's stdout and stderr are the engine's own, so its log lines pass through unchanged. It
//! runs in a process group of its own and every signal goes to the whole group: a terminal's
//! Ctrl-C reaches only the engine, which stops the child after draining its own requests, and
//! nothing the child started is left behind.
//!
//! A child that exits before it ever answered is a boot failure, not something to retry: a broken
//! build or configuration would otherwise restart forever behind a healthy-looking engine. So is
//! one that has not answered within the startup timeout, which is stopped first.
//!
//! Once the child has answered, a watchdog asks it for `/healthz` on a connection of its own every
//! [`Liveness::interval`]. A child that misses [`Liveness::failures`] checks in a row (its event
//! loop is stuck, say) is stopped like one that exited, and started anew.
//!
//! A shutdown is heard in every wait, and stopping the child for one has a deadline that covers
//! the kill and the reap after it as well.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::config::{Config, Liveness, Secret, WebCommand};
use crate::log;
use crate::metrics::{Counter, Gauge, RegisterError, Registry};
use crate::proxy::{LOOPBACK, Upstream};

const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A child that stayed up this long starts the pauses over when it next dies.
const STABLE_AFTER: Duration = Duration::from_secs(60);
const PROBE_INTERVAL: Duration = Duration::from_millis(100);
const PROBE_DEADLINE: Duration = Duration::from_secs(2);
const SLOW_START: Duration = Duration::from_secs(30);
/// Of the time a shutdown gives the child to be gone, what is kept for killing it and reaping it
/// when it does not exit on SIGTERM.
pub const KILL_RESERVE: Duration = Duration::from_secs(2);
/// Said of a child that is still there when the time for reaping it is over.
const UNREAPED: &str = "the killed web process has not ended; leaving it behind";

/// What of the engine's environment the child gets, by name: where programs and its home are,
/// the user, the locale, the time zone and the terminal, and the settings of Bun, Node and Astro.
/// Nothing else: not octarr's own settings (the setup code, the metrics token, the database's
/// place), and not the apps' credentials, whatever they are named and whenever a configuration
/// starts to name them. The configuration refuses a credential in a variable that would pass.
const PASSED: [&str; 22] = [
	"CI",
	"COLORTERM",
	"FORCE_COLOR",
	"HOME",
	"LANG",
	"LANGUAGE",
	"LOGNAME",
	"NODE_ENV",
	"NODE_EXTRA_CA_CERTS",
	"NODE_OPTIONS",
	"NO_COLOR",
	"PATH",
	"SHELL",
	"SSL_CERT_DIR",
	"SSL_CERT_FILE",
	"TERM",
	"TMPDIR",
	"TZ",
	"USER",
	"XDG_CACHE_HOME",
	"XDG_CONFIG_HOME",
	"XDG_RUNTIME_DIR",
];

/// The same, by the start of the name: the locale's categories, Bun's and Astro's settings.
const PASSED_PREFIXES: [&str; 3] = ["ASTRO_", "BUN_", "LC_"];

/// Whether the child gets the engine's variable `name`.
#[must_use]
pub fn passes_to_web(name: &str) -> bool {
	PASSED.contains(&name)
		|| PASSED_PREFIXES
			.iter()
			.any(|prefix| name.starts_with(prefix))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebStatus {
	/// Started, not answering yet.
	Starting,
	/// Answering requests.
	Ready,
	/// Exited or stopped answering; waiting out the pause before the next start.
	Down,
	/// Being stopped for shutdown.
	Stopping,
}

/// How far a shutdown has gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stop {
	Running,
	/// The engine is finishing its open requests: the child stays up for them, and one that ends
	/// now is not started again.
	Draining,
	/// Send SIGTERM and wait, within the stop timeout, for the child to exit.
	Graceful,
	/// A second signal: kill the child now.
	Now,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
	/// Stopped on request; `clean` when the child exited with code 0 or on the SIGTERM it was sent.
	Stopped { clean: bool },
	/// The child exited before it ever answered. The code is never 0.
	FailedAtBoot(i32),
}

/// The supervisor's series.
#[derive(Debug, Clone)]
pub struct WebMetrics {
	up: Gauge<0>,
	restarts: Counter<0>,
}

impl WebMetrics {
	pub fn register(registry: &Registry) -> Result<Self, RegisterError> {
		let metrics = Self {
			up: registry.gauge(
				"octarr_web_up",
				"Whether the web process is answering requests (1) or not (0)",
				[],
			)?,
			restarts: registry.counter(
				"octarr_web_restarts_total",
				"Times the engine started the web process again after it exited or hung",
				[],
			)?,
		};

		metrics.up.set([], 0.0);
		metrics.restarts.add([], 0.0);
		Ok(metrics)
	}
}

/// What the engine sets in the child's environment, beside what [`passes_to_web`] lets through: the
/// secret, a plain-HTTP listener on loopback behind the engine, and the way back to the engine,
/// where the pages ask what to make of a form (`/internal/auth/…`).
#[must_use]
pub fn web_environment(config: &Config, secret: &Secret) -> Vec<(&'static str, OsString)> {
	vec![
		("OCTARR_ENGINE_SECRET", secret.expose().into()),
		(
			"OCTARR_ENGINE_URL",
			format!("http://{}", config.http.local_authority()).into(),
		),
		("OCTARR_HOST", LOOPBACK.into()),
		("OCTARR_PORT", config.web.port.to_string().into()),
	]
}

/// The pause before the next start: 500 ms, doubling up to 30 s, and from the beginning again
/// after a child that stayed up for a minute.
#[derive(Debug)]
struct Backoff(Duration);

impl Backoff {
	fn new() -> Self {
		Self(INITIAL_BACKOFF)
	}

	/// The pause after a child that ran for `ran_for`.
	fn after(&mut self, ran_for: Duration) -> Duration {
		if ran_for >= STABLE_AFTER {
			self.0 = INITIAL_BACKOFF;
		}

		let pause = self.0;
		self.0 = (pause * 2).min(MAX_BACKOFF);
		pause
	}
}

pub struct Supervisor {
	command: WebCommand,
	dir: PathBuf,
	env: Vec<(&'static str, OsString)>,
	upstream: Upstream,
	startup_timeout: Duration,
	liveness: Liveness,
	stop_timeout: Duration,
	metrics: WebMetrics,
	status: watch::Sender<WebStatus>,
}

impl Supervisor {
	/// A supervisor for the configured web process, and where to read its status. `stop_timeout` is
	/// how long a shutdown gives the child to be gone: it has that minus [`KILL_RESERVE`] to exit
	/// on its own, then it is killed.
	#[must_use]
	pub fn new(
		config: &Config,
		secret: &Secret,
		upstream: Upstream,
		metrics: WebMetrics,
		stop_timeout: Duration,
	) -> (Self, watch::Receiver<WebStatus>) {
		let (status, receiver) = watch::channel(WebStatus::Starting);

		(
			Self {
				command: config.web.command.clone(),
				dir: config.web.dir.clone(),
				env: web_environment(config, secret),
				upstream,
				startup_timeout: config.web.startup_timeout,
				liveness: config.web.liveness,
				stop_timeout,
				metrics,
				status,
			},
			receiver,
		)
	}

	fn spawn(&self) -> std::io::Result<Child> {
		let mut command = match &self.command {
			WebCommand::Bun => {
				let mut command = Command::new("bun");
				command.arg("src/start.ts");
				command
			}
			WebCommand::Shell(line) => {
				let mut command = Command::new("/bin/sh");
				command.arg("-c").arg(format!("exec {line}"));
				command
			}
		};

		// Cleared, then filled from a list: a variable the engine was started with is the
		// child's only when it is known to be harmless
		command
			.env_clear()
			.envs(std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(passes_to_web)));

		command
			.current_dir(&self.dir)
			.envs(self.env.iter().map(|(name, value)| (name, value)))
			.stdin(Stdio::null())
			.stdout(Stdio::inherit())
			.stderr(Stdio::inherit())
			.process_group(0)
			.kill_on_drop(true)
			.spawn()
	}

	fn set_status(&self, status: WebStatus) {
		self.status.send_replace(status);
		self.metrics
			.up
			.set([], f64::from(u8::from(status == WebStatus::Ready)));
	}

	/// Whether something already listens on the child's port: a child left behind by an engine
	/// that was killed would answer probes without knowing this boot's secret.
	fn port_taken(&self) -> bool {
		std::net::TcpListener::bind((LOOPBACK, self.upstream.port())).is_err()
	}

	/// Runs until `stop` says to stop the child, or until a child that ended while the engine was
	/// draining is not started again, or until the first child fails before it answered.
	pub async fn run(self, mut stop: watch::Receiver<Stop>) -> Outcome {
		let mut backoff = Backoff::new();
		let mut ever_ready = false;

		loop {
			if *stop.borrow() != Stop::Running {
				return Outcome::Stopped { clean: true };
			}

			if self.port_taken() {
				log::error(format_args!(
					"port {LOOPBACK}:{} for the web process is in use (OCTARR_WEB_PORT)",
					self.upstream.port()
				));

				if !ever_ready {
					return Outcome::FailedAtBoot(1);
				}

				if wait_or_stop(&mut stop, backoff.after(Duration::ZERO)).await {
					return Outcome::Stopped { clean: true };
				}

				continue;
			}

			self.set_status(WebStatus::Starting);

			let mut child = match self.spawn() {
				Ok(child) => child,
				Err(error) => {
					log::error(format_args!(
						"cannot start the web process in {}: {error}",
						self.dir.display()
					));
					return Outcome::FailedAtBoot(1);
				}
			};

			let group = Group::of(&child);
			let started = Instant::now();

			let event = self
				.attend(&mut child, started, &mut stop, &mut ever_ready)
				.await;

			let silent = matches!(event, Event::Silent);
			let exit = match event {
				Event::Exited(status) => Some(status),
				Event::Hung => {
					log::error(format_args!(
						"the web process stopped answering ({} liveness checks in a row); stopping it",
						self.liveness.failures
					));
					self.stop_unanswering(&mut child, group, &mut stop, self.liveness.timeout)
						.await
				}
				Event::Silent => {
					log::error(format_args!(
						"the web process did not answer within {} ms of starting; stopping it",
						self.startup_timeout.as_millis()
					));
					// Not the watchdog's timeout, which says how long a check may take and may be
					// set far beyond what a failed start should wait: the shutdown's own bound
					let patience = self.stop_timeout.saturating_sub(KILL_RESERVE);
					self.stop_unanswering(&mut child, group, &mut stop, patience)
						.await
				}
				Event::Ready | Event::Stop => return self.terminate(child, group, &mut stop).await,
			};

			let Some(exit) = exit else {
				// The shutdown came while a child that does not answer was being stopped. It has
				// had its SIGTERM, so it gets no second wait
				log::warn(format_args!(
					"shutting down: killing the web process that does not answer"
				));
				self.kill(&mut child, group, Instant::now() + KILL_RESERVE)
					.await;
				self.set_status(WebStatus::Down);
				return Outcome::Stopped { clean: false };
			};

			self.set_status(WebStatus::Down);
			// Whatever the child started must not outlive it, or hold its port
			group.signal(Signal::SIGKILL);
			let code = exit_code(exit.as_ref().ok());

			if !ever_ready {
				// One that never answered was stopped by the engine: its code says nothing
				if silent {
					return Outcome::FailedAtBoot(1);
				}

				log::error(format_args!(
					"the web process exited with code {code} before it answered"
				));
				return Outcome::FailedAtBoot(if code == 0 { 1 } else { code });
			}

			// A new child would start only to be stopped once the open requests are done
			if *stop.borrow() != Stop::Running {
				log::error(format_args!(
					"the web process exited with code {code} during the shutdown; not starting it again"
				));
				return Outcome::Stopped { clean: true };
			}

			let pause = backoff.after(started.elapsed());
			self.metrics.restarts.inc([]);
			log::error(format_args!(
				"the web process exited with code {code}; restarting in {} ms",
				pause.as_millis()
			));

			if wait_or_stop(&mut stop, pause).await {
				return Outcome::Stopped { clean: true };
			}
		}
	}

	/// Waits on a child that was just started for what ends its run: its exit, the startup timeout
	/// before it answered, a failed watchdog after, or the stop. Sets `ever_ready` once it answers.
	async fn attend(
		&self,
		child: &mut Child,
		started: Instant,
		stop: &mut watch::Receiver<Stop>,
		ever_ready: &mut bool,
	) -> Event {
		let event = tokio::select! {
			ready = self.wait_ready(child) => match ready {
				Ok(()) => Event::Ready,
				Err(status) => Event::Exited(status),
			},
			() = tokio::time::sleep(self.startup_timeout) => Event::Silent,
			() = reached(stop, Stop::Graceful) => Event::Stop,
		};

		if !matches!(event, Event::Ready) {
			return event;
		}

		*ever_ready = true;
		self.set_status(WebStatus::Ready);
		log::info(format_args!(
			"web process ready on {LOOPBACK}:{} after {} ms",
			self.upstream.port(),
			started.elapsed().as_millis()
		));

		let probe = || async { self.upstream.probe(self.liveness.timeout).await.map(|_| ()) };

		tokio::select! {
			status = child.wait() => Event::Exited(status),
			() = reached(stop, Stop::Graceful) => Event::Stop,
			() = watch_liveness(self.liveness, probe) => Event::Hung,
		}
	}

	/// Asks for `/healthz` until the child answers at all, or returns how it exited first.
	async fn wait_ready(&self, child: &mut Child) -> Result<(), std::io::Result<ExitStatus>> {
		let mut announced = false;
		let started = Instant::now();

		loop {
			tokio::select! {
				status = child.wait() => return Err(status),
				answer = self.upstream.probe(PROBE_DEADLINE) => {
					if answer.is_ok() {
						return Ok(());
					}
				}
			}

			if !announced && started.elapsed() > SLOW_START {
				announced = true;
				log::warn(format_args!(
					"still waiting for the web process to answer on {LOOPBACK}:{}",
					self.upstream.port()
				));
			}

			tokio::select! {
				status = child.wait() => return Err(status),
				() = tokio::time::sleep(PROBE_INTERVAL) => {}
			}
		}
	}

	/// Stops a child that does not answer, within one deadline: SIGTERM, which a stuck event loop
	/// may never handle, SIGKILL after `patience`, and [`KILL_RESERVE`] more for the reap. Returns
	/// how it ended, for the restart path, or `None` when a shutdown came first: `patience` may be
	/// the operator's to set, and a shutdown must not wait it out.
	async fn stop_unanswering(
		&self,
		child: &mut Child,
		group: Group,
		stop: &mut watch::Receiver<Stop>,
		patience: Duration,
	) -> Option<std::io::Result<ExitStatus>> {
		let deadline = Instant::now() + patience + KILL_RESERVE;
		self.set_status(WebStatus::Down);
		group.signal(Signal::SIGTERM);

		tokio::select! {
			status = child.wait() => return Some(status),
			() = tokio::time::sleep(patience) => {}
			() = reached(stop, Stop::Graceful) => return None,
		}

		log::error(format_args!(
			"the web process ignored SIGTERM for {} ms; killing it",
			patience.as_millis()
		));
		group.signal(Signal::SIGKILL);

		tokio::select! {
			status = child.wait() => Some(status),
			() = tokio::time::sleep_until(deadline) => {
				log::error(format_args!("{UNREAPED}"));
				Some(Err(std::io::Error::other(UNREAPED)))
			}
			() = reached(stop, Stop::Graceful) => None,
		}
	}

	/// SIGKILL to the whole group, then a wait until `deadline` for the child to be reaped. One
	/// that is not reaped by then (it sits in the kernel, on a disk that does not answer, say) is
	/// left behind rather than waited for.
	async fn kill(&self, child: &mut Child, group: Group, deadline: Instant) {
		group.signal(Signal::SIGKILL);

		if tokio::time::timeout_at(deadline, child.wait())
			.await
			.is_err()
		{
			log::error(format_args!("{UNREAPED}"));
		}
	}

	/// Stops the child for a shutdown, within one deadline that starts here and covers all of it:
	/// SIGTERM and a wait for the child to exit on its own, SIGKILL [`KILL_RESERVE`] before the
	/// deadline or at once on [`Stop::Now`], and the reap after the kill.
	async fn terminate(
		&self,
		mut child: Child,
		group: Group,
		stop: &mut watch::Receiver<Stop>,
	) -> Outcome {
		let deadline = Instant::now() + self.stop_timeout;
		let patience = self.stop_timeout.saturating_sub(KILL_RESERVE);
		self.set_status(WebStatus::Stopping);
		// The child may have exited already; then there is nothing to signal
		group.signal(Signal::SIGTERM);

		let hurry = async {
			while *stop.borrow_and_update() != Stop::Now {
				if stop.changed().await.is_err() {
					std::future::pending::<()>().await;
				}
			}
		};

		let clean = tokio::select! {
			status = child.wait() => {
				let code = exit_code(status.as_ref().ok());

				match code {
					0 => log::info(format_args!("web process exited with code 0")),
					// It has no handler for the signal and ended on it: it stopped as asked
					TERMINATED => log::info(format_args!("web process stopped on SIGTERM")),
					_ => log::error(format_args!("web process exited with code {code}")),
				}

				matches!(code, 0 | TERMINATED)
			}
			() = tokio::time::sleep(patience) => {
				log::error(format_args!(
					"web process still running after {} s; killing it",
					patience.as_secs()
				));
				false
			}
			() = hurry => {
				log::warn(format_args!("second signal: killing the web process"));
				false
			}
		};

		if clean {
			// Whatever the child started must not outlive it
			group.signal(Signal::SIGKILL);
		} else {
			self.kill(&mut child, group, deadline).await;
		}

		self.set_status(WebStatus::Down);
		Outcome::Stopped { clean }
	}
}

/// The child's process group, which outlives the handle on the child itself.
#[derive(Debug, Clone, Copy)]
struct Group(Option<Pid>);

impl Group {
	/// The child leads a group of its own (`process_group(0)`), so its pid names the group.
	fn of(child: &Child) -> Self {
		Self(
			child
				.id()
				.and_then(|pid| i32::try_from(pid).ok())
				.map(Pid::from_raw),
		)
	}

	/// Signals every process of the group. A group that is gone already is nothing to report.
	fn signal(self, signal: Signal) {
		if let Some(group) = self.0 {
			let _ = killpg(group, signal);
		}
	}
}

/// What a child did while the supervisor waited on it.
#[derive(Debug)]
enum Event {
	Ready,
	Exited(std::io::Result<ExitStatus>),
	/// Missed too many liveness checks in a row.
	Hung,
	/// Never answered within the startup timeout.
	Silent,
	Stop,
}

/// [`exit_code`] of a process that SIGTERM ended, as a shell in between reports it too.
const TERMINATED: i32 = 128 + Signal::SIGTERM as i32;

/// An exit code for logs and for the engine's own exit: the child's code, or 128 + signal number.
fn exit_code(status: Option<&ExitStatus>) -> i32 {
	use std::os::unix::process::ExitStatusExt as _;

	status.map_or(1, |status| {
		status
			.code()
			.or_else(|| status.signal().map(|signal| 128 + signal))
			.unwrap_or(1)
	})
}

/// Resolves once the child has missed [`Liveness::failures`] checks in a row; never when the
/// watchdog is off. Any answer to a check counts: a slow page or a burst of requests delays the
/// answer by milliseconds, while a stuck event loop never answers.
async fn watch_liveness<C, F>(liveness: Liveness, mut check: C)
where
	C: FnMut() -> F,
	F: Future<Output = Result<(), String>>,
{
	let Some(interval) = liveness.interval else {
		return std::future::pending().await;
	};
	let mut missed = 0_u32;

	loop {
		tokio::time::sleep(interval).await;

		match check().await {
			Ok(()) => {
				if missed > 0 {
					log::info(format_args!(
						"web process answering again after {missed} missed liveness checks"
					));
				}

				missed = 0;
			}
			Err(error) => {
				missed += 1;
				log::warn(format_args!(
					"liveness check {missed}/{} failed: {error}",
					liveness.failures
				));

				if missed >= liveness.failures {
					return;
				}
			}
		}
	}
}

/// Resolves once `stop` is at `stage` or beyond it (or its sender is gone).
async fn reached(stop: &mut watch::Receiver<Stop>, stage: Stop) {
	while *stop.borrow_and_update() < stage {
		if stop.changed().await.is_err() {
			return;
		}
	}
}

/// Sleeps for `delay`; `true` when the shutdown began first, which is when nothing is started any
/// more.
async fn wait_or_stop(stop: &mut watch::Receiver<Stop>, delay: Duration) -> bool {
	tokio::select! {
		() = tokio::time::sleep(delay) => false,
		() = reached(stop, Stop::Draining) => true,
	}
}

#[cfg(test)]
mod tests;
