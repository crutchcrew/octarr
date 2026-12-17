//! The octarr binary: the composition root. It is the only network listener, runs the web process
//! (the Astro app on Bun) as a supervised child on a loopback port, and proxies to it.
//!
//! The boot and the shutdown are written out in [`run`] as ordered steps. A part that owns a new
//! resource adds a step to each: where the resource opens in the boot, and how it closes in
//! [`shutdown::LastSteps`].

mod api;
mod apps;
mod boot;
mod cli;
mod database;
mod discover;
mod health;
mod jobs;
mod manage;
mod notify;
mod reload;
mod saved;
mod services;
mod shutdown;
#[cfg(all(test, feature = "ts"))]
mod types;

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use octarr_core::config::files::AppsConfig;
use octarr_core::config::{Config, Env, Launch};
use octarr_core::log;
use octarr_core::server::Listening;
use octarr_core::supervisor::{Outcome, Stop};

use crate::cli::Command;
use crate::shutdown::{LAST_STEPS, LastSteps};

fn main() -> ExitCode {
	std::panic::set_hook(Box::new(said_where));

	match cli::parse(std::env::args().skip(1)) {
		Command::Serve(launch) => with_config(launch, |config| block_on(true, run(config))),
		// The check only needs the port, which is the same however the engine was launched
		Command::Healthcheck => {
			with_config(Launch::Serve, |config| block_on(false, healthcheck(config)))
		}
		Command::ConfigCheck(launch) => with_config(launch, |config| config_check(&config)),
		Command::Remote(remote) => block_on(false, remote_command(remote)),
		Command::Version => print(&format!("octarr {}\n", boot::VERSION)),
		Command::Help => print(cli::USAGE),
		Command::Misused(problem) => {
			eprintln!("octarr: {problem}\nRun `octarr --help` for the usage.");
			ExitCode::from(cli::remote::EXIT_USAGE)
		}
		Command::Unknown(words) => {
			eprintln!("octarr: unknown command \"{words}\"\n\n{}", cli::USAGE);
			ExitCode::from(2)
		}
	}
}

/// Logs where a panic happened and not what it said. A panic's message is written by whoever
/// panicked, a service or a library reading an app's answer, and can carry what that answer
/// held; the place in the code is enough to find it.
fn said_where(info: &std::panic::PanicHookInfo<'_>) {
	match info.location() {
		Some(location) => log::error(format_args!(
			"a panic at {}:{}",
			location.file(),
			location.line()
		)),
		None => log::error(format_args!("a panic")),
	}
}

/// Answers on stdout, which is for what a command was asked to print; the log goes to stderr.
fn print(text: &str) -> ExitCode {
	match std::io::stdout().lock().write_all(text.as_bytes()) {
		Ok(()) => ExitCode::SUCCESS,
		Err(_) => ExitCode::FAILURE,
	}
}

/// Every command but the version and the help starts from a valid configuration.
fn with_config(launch: Launch, then: impl FnOnce(Config) -> ExitCode) -> ExitCode {
	match Config::load(launch) {
		Ok(config) => then(config),
		Err(error) => {
			eprintln!("{error}");
			ExitCode::FAILURE
		}
	}
}

fn block_on(many_threads: bool, work: impl Future<Output = ExitCode>) -> ExitCode {
	let mut builder = if many_threads {
		tokio::runtime::Builder::new_multi_thread()
	} else {
		tokio::runtime::Builder::new_current_thread()
	};

	match builder.enable_all().build() {
		Ok(runtime) => {
			let code = runtime.block_on(work);
			// The shutdown has run its steps within their bounds by now. Blocking work that is
			// still going (the check of a backup's copy nobody waits for any more) must not hold
			// the exit past them: the database is closed, and a copy left behind is removed by
			// a later backup.
			runtime.shutdown_background();
			code
		}
		Err(error) => {
			log::error(format_args!("cannot start the runtime: {error}"));
			ExitCode::FAILURE
		}
	}
}

/// Checks the config directory as a reload would, and prints what it holds with every secret
/// masked, or every problem.
fn config_check(config: &Config) -> ExitCode {
	let ids = match services::registrar() {
		Ok(registrar) => registrar.ids(),
		Err(problem) => return failed(problem),
	};

	match AppsConfig::load(
		config.apps.config_dir.as_deref(),
		&Env::from_process(),
		&ids,
	) {
		Ok(apps) => print(&format!("The settings are valid.\n{}", apps.describe())),
		Err(error) => {
			eprintln!("{error}");
			ExitCode::FAILURE
		}
	}
}

async fn healthcheck(config: Config) -> ExitCode {
	match health::check(&config.http.local_authority()).await {
		Ok(()) => ExitCode::SUCCESS,
		Err(problem) => {
			eprintln!("octarr healthcheck: {problem}");
			ExitCode::FAILURE
		}
	}
}

/// Asks a running octarr over its API. Reads only the environment, never the configuration.
async fn remote_command(remote: cli::Remote) -> ExitCode {
	let env = |name: &str| std::env::var(name).ok();
	let surroundings = cli::remote::Surroundings {
		env: &env,
		now: octarr_core::db::unix_ms(),
	};

	ExitCode::from(
		cli::remote::run(
			remote,
			&surroundings,
			&mut std::io::stdout(),
			&mut std::io::stderr(),
		)
		.await,
	)
}

/// A boot step that failed: said once, then the process ends.
fn failed(problem: impl std::fmt::Display) -> ExitCode {
	log::error(format_args!("{problem}"));
	ExitCode::FAILURE
}

/// A boot step that failed once something was open: said once, then what the boot opened so far
/// is closed, then the process ends.
async fn failed_after(last: LastSteps, problem: impl std::fmt::Display) -> ExitCode {
	let code = failed(problem);
	// The exit is a failure already, whatever closing adds to it
	let _ = last.run(LAST_STEPS).await;
	code
}

/// What ended the run.
enum Ending {
	/// SIGTERM or SIGINT.
	Signal,
	/// The web process is gone for good: it failed before it ever answered.
	Web(Outcome),
}

/// The exit code for a web process that failed at boot: its own, which is never 0.
fn boot_failure(code: i32) -> ExitCode {
	ExitCode::from(
		u8::try_from(code)
			.ok()
			.filter(|code| *code != 0)
			.unwrap_or(1),
	)
}

#[expect(
	clippy::too_many_lines,
	reason = "the boot and the shutdown are written out here as ordered steps, to be read in one place"
)]
async fn run(config: Config) -> ExitCode {
	let config = Arc::new(config);
	// What the shutdown runs last: each boot step that opens something adds how to close it
	let mut last = LastSteps::new();

	// ── Boot. In this order; a step that fails ends the process before the next one runs. ──

	// 1. Signals, so one that arrives during the boot is not lost
	let mut signals = match boot::Signals::install() {
		Ok(signals) => signals,
		Err(problem) => return failed(problem),
	};

	// 2. The metrics registry every later step registers its series in
	let metrics = match boot::metrics() {
		Ok(metrics) => metrics,
		Err(problem) => return failed(problem),
	};

	// 3. The services, checked as they register: a bad declaration stops the boot here
	let registrar = match services::registrar() {
		Ok(registrar) => registrar,
		Err(problem) => return failed(problem),
	};

	// 4. The database: opened and migrated before anything can ask for it, and before the web
	//    process is started, so a database this binary can't use stops the boot with nothing
	//    running. The head's own migrations run first, then each service's, whether it is on or
	//    off, in the order they registered. Its close is the last of the last steps.
	let (db, database_ready) =
		match database::open(&config.storage, &registrar.migrations(), &metrics.registry).await {
			Ok(opened) => opened,
			Err(problem) => return failed(problem),
		};
	last.add("close the database", database::close(db.clone()));

	// 5. The secret of this boot, which the web process proves itself with, and sign-in over the
	//    database: who may ask for what. The setup code is printed here while no account exists.
	let secret = match boot::secret() {
		Ok(secret) => secret,
		Err(problem) => return failed_after(last, problem).await,
	};
	let auth = match boot::auth(&config, &db, &secret, &metrics).await {
		Ok(auth) => auth,
		Err(problem) => return failed_after(last, problem).await,
	};

	// 6. The services, mounted, and the apps from the config directory, which turn each one on
	//    or off. A configuration with a problem leaves every app out until it is fixed: the
	//    Apps page says what the problem is.
	let mut mounted = match services::mount(
		registrar,
		&config,
		&db,
		&metrics.registry,
		auth.events().clone(),
	)
	.await
	{
		Ok(mounted) => mounted,
		Err(problem) => return failed_after(last, problem).await,
	};

	// 7. The jobs: the head's own, then each service's and the probe of the apps. They stop
	//    before the database closes.
	let jobs = match jobs::start(
		&db,
		&auth,
		&config.storage,
		&metrics.registry,
		mounted.jobs(),
	)
	.await
	{
		Ok(jobs) => jobs,
		Err(problem) => return failed_after(last, problem).await,
	};
	mounted.started(&jobs);
	last.add("stop the jobs", async {
		jobs::stop(jobs).await;
		Ok(())
	});

	// 8. Reloads, on SIGHUP and whenever the config directory changes. They stop first.
	let watching = mounted.watch(signals.hangups());
	last.add("stop the reloads", async move {
		watching.abort();
		Ok(())
	});

	// 9. The public listener. Bound before the web process starts, so a taken port stops the boot
	//    before anything else runs.
	let listener = match boot::listen(&config.http).await {
		Ok(listener) => listener,
		Err(problem) => return failed_after(last, problem).await,
	};

	// 10. The web process, with the secret and without the apps' credentials
	let mut web = boot::start_web(&config, &secret, metrics.web.clone());

	// 11. Serve. Until the web process answers, pages get the engine's own 503.
	log::info(format_args!(
		"listening on http://{} (web process on 127.0.0.1:{})",
		listener.local_addr().map_or_else(
			|_| config.http.port.to_string(),
			|address| address.to_string()
		),
		config.web.port
	));
	// The gate passes what the services opened, such as a webhook, to the route that checks it
	if !auth.open_routes(mounted.open_routes()) {
		log::warn(format_args!(
			"the open routes were already set; the first ones stand"
		));
	}
	let mut serving = boot::serve(
		listener,
		Arc::clone(&config),
		metrics,
		auth,
		&web,
		mounted.routes(),
		vec![database_ready],
		Some(mounted.pages()),
	);

	// ── Run, until a signal or until the web process fails before it ever answered. ──

	let ending = tokio::select! {
		name = signals.next() => {
			log::info(format_args!(
				"{name} received: draining requests, then stopping the web process"
			));
			Ending::Signal
		}
		outcome = &mut web.supervised => Ending::Web(outcome.unwrap_or(Outcome::FailedAtBoot(1))),
	};
	let stopping = Instant::now();

	// ── Shutdown. In this order, each step within its own bound (`shutdown`). ──

	// 1. Stop accepting, and let the requests in flight finish while the web process still
	//    answers them: it stays up, but one that ends now is not started again. A second signal
	//    closes the requests now. Either way the step is over only when every connection has
	//    ended, so nothing of a request is left when the web process is stopped.
	serving.told.send_replace(Listening::Draining);
	web.stop.send_replace(Stop::Draining);

	tokio::select! {
		_ = &mut serving.served => {}
		name = signals.next() => {
			log::warn(format_args!("{name} again: closing open requests now"));
			serving.told.send_replace(Listening::Closing);
			let _ = (&mut serving.served).await;
		}
	}

	// 2. Stop the web process: SIGTERM and its own exit, or a kill on another signal. One deadline
	//    (`STOP_WEB`) covers the wait, the kill and the reap.
	let outcome = match ending {
		Ending::Web(outcome) => outcome,
		Ending::Signal => {
			web.stop.send_replace(Stop::Graceful);

			let stopped = tokio::select! {
				outcome = &mut web.supervised => outcome,
				_ = signals.next() => {
					web.stop.send_replace(Stop::Now);
					(&mut web.supervised).await
				}
			};

			stopped.unwrap_or(Outcome::Stopped { clean: false })
		}
	};

	// 3. The last steps: no request is open and the web process has exited, so what the boot
	//    opened can close, last opened first: the jobs stop, then the database closes.
	let closed = last.run(LAST_STEPS).await;

	log::info(format_args!(
		"stopped in {} ms",
		stopping.elapsed().as_millis()
	));

	match outcome {
		// Clean only when what the boot opened was closed too, and in time
		Outcome::Stopped { clean: true } if closed.is_ok() => ExitCode::SUCCESS,
		Outcome::Stopped { .. } => ExitCode::FAILURE,
		Outcome::FailedAtBoot(code) => boot_failure(code),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_boot_failure_never_exits_with_success() {
		assert_eq!(boot_failure(7), ExitCode::from(7));
		assert_eq!(boot_failure(137), ExitCode::from(137));
		assert_eq!(boot_failure(0), ExitCode::from(1));
		assert_eq!(boot_failure(-1), ExitCode::from(1));
		assert_eq!(boot_failure(256), ExitCode::from(1));
	}
}
