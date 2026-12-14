use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;

use super::*;
use crate::config::Env;

const HOUR: Duration = Duration::from_hours(1);

fn liveness(interval_ms: u64, failures: u32) -> Liveness {
	Liveness {
		interval: (interval_ms > 0).then(|| Duration::from_millis(interval_ms)),
		timeout: Duration::from_millis(50),
		failures,
	}
}

/// A check that answers as scripted, then keeps answering.
fn scripted(answers: &[bool]) -> impl FnMut() -> std::future::Ready<Result<(), String>> {
	let answers = RefCell::new(answers.iter().copied().collect::<VecDeque<_>>());

	move || {
		let answered = answers.borrow_mut().pop_front().unwrap_or(true);

		std::future::ready(if answered {
			Ok(())
		} else {
			Err("no answer".to_owned())
		})
	}
}

#[tokio::test(start_paused = true)]
async fn the_watchdog_gives_up_after_the_configured_misses_in_a_row() {
	let started = Instant::now();

	watch_liveness(liveness(200, 3), scripted(&[false, false, false])).await;

	assert_eq!(started.elapsed(), Duration::from_millis(600));
}

#[tokio::test(start_paused = true)]
async fn an_answer_starts_the_count_of_misses_over() {
	let started = Instant::now();

	watch_liveness(liveness(200, 2), scripted(&[false, true, false, false])).await;

	assert_eq!(started.elapsed(), Duration::from_millis(800));
}

#[tokio::test(start_paused = true)]
async fn the_watchdog_leaves_an_answering_child_alone() {
	let watching = watch_liveness(liveness(200, 1), scripted(&[]));

	assert!(tokio::time::timeout(HOUR, watching).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_watchdog_that_is_off_never_fires() {
	let watching = watch_liveness(liveness(0, 1), scripted(&[false]));

	assert!(tokio::time::timeout(HOUR, watching).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_check_waits_for_the_one_before_it() {
	// Each check takes as long as a whole interval: the next starts an interval after it ended
	let started = Instant::now();
	let slow = || async {
		tokio::time::sleep(Duration::from_millis(200)).await;
		Err("no answer".to_owned())
	};

	watch_liveness(liveness(200, 2), slow).await;

	assert_eq!(started.elapsed(), Duration::from_millis(800));
}

#[test]
fn the_pause_doubles_up_to_half_a_minute() {
	let mut backoff = Backoff::new();
	let pauses: Vec<u128> = (0..8)
		.map(|_| backoff.after(Duration::from_secs(1)).as_millis())
		.collect();

	assert_eq!(pauses, [500, 1000, 2000, 4000, 8000, 16000, 30000, 30000]);
}

#[test]
fn a_child_that_stayed_up_starts_the_pauses_over() {
	let mut backoff = Backoff::new();

	for _ in 0..5 {
		backoff.after(Duration::from_secs(1));
	}

	assert_eq!(
		backoff.after(Duration::from_secs(59)),
		Duration::from_secs(16)
	);
	assert_eq!(backoff.after(STABLE_AFTER), INITIAL_BACKOFF);
	assert_eq!(
		backoff.after(Duration::from_secs(1)),
		Duration::from_secs(1)
	);
}

#[tokio::test(start_paused = true)]
async fn a_pause_ends_early_when_a_stop_comes() {
	let (sender, mut stop) = watch::channel(Stop::Running);
	let started = Instant::now();

	tokio::spawn(async move {
		tokio::time::sleep(Duration::from_secs(1)).await;
		let _ = sender.send(Stop::Graceful);
	});

	assert!(wait_or_stop(&mut stop, Duration::from_secs(30)).await);
	assert_eq!(started.elapsed(), Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn draining_ends_a_pause_but_does_not_stop_a_child() {
	let (sender, mut stop) = watch::channel(Stop::Running);
	let started = Instant::now();
	sender.send_replace(Stop::Draining);

	// Nothing is started any more
	assert!(wait_or_stop(&mut stop, Duration::from_secs(30)).await);
	assert_eq!(started.elapsed(), Duration::ZERO);

	// The child that runs stays up for the requests still open
	let stopping = reached(&mut stop, Stop::Graceful);
	assert!(tokio::time::timeout(HOUR, stopping).await.is_err());

	sender.send_replace(Stop::Now);
	reached(&mut stop, Stop::Graceful).await;
}

#[tokio::test(start_paused = true)]
async fn a_pause_runs_its_length_without_a_stop() {
	let (_sender, mut stop) = watch::channel(Stop::Running);
	let started = Instant::now();

	assert!(!wait_or_stop(&mut stop, Duration::from_secs(30)).await);
	assert_eq!(started.elapsed(), Duration::from_secs(30));
}

#[test]
fn an_exit_code_is_the_childs_or_names_the_signal() {
	assert_eq!(exit_code(Some(&ExitStatus::from_raw(7 << 8))), 7);
	assert_eq!(exit_code(Some(&ExitStatus::from_raw(0))), 0);
	// Killed by SIGKILL (9)
	assert_eq!(exit_code(Some(&ExitStatus::from_raw(9))), 137);
	assert_eq!(exit_code(Some(&ExitStatus::from_raw(15))), TERMINATED);
	assert_eq!(TERMINATED, 143);
	assert_eq!(exit_code(None), 1);
}

#[test]
fn the_child_listens_on_loopback_behind_the_engine() {
	let config = Config::from_env(
		&[
			("OCTARR_HOST", "0.0.0.0"),
			("OCTARR_PORT", "8080"),
			("OCTARR_WEB_PORT", "8081"),
			("OCTARR_WEB_COMMAND", "true"),
			("OCTARR_TRUST_PROXY", "10.0.0.0/8"),
			("OCTARR_DATA_DIR", "state"),
			("OCTARR_DATABASE_PATH", "/var/lib/octarr/engine.db"),
			("OCTARR_BACKUP_DIR", "/var/backups/octarr"),
			("OCTARR_METRICS_TOKEN", "0123456789abcdef0123456789abcdef"),
			("OCTARR_SETUP_TOKEN", "a-setup-code"),
		]
		.into_iter()
		.collect::<Env>(),
		Path::new("/srv/octarr"),
	)
	.unwrap_or_else(|e| panic!("{e}"));
	let secret = Secret::new("per-boot".to_owned());

	let env: Vec<(&str, String)> = web_environment(&config, &secret)
		.into_iter()
		.map(|(name, value)| (name, value.to_string_lossy().into_owned()))
		.collect();

	assert_eq!(
		env,
		[
			("OCTARR_ENGINE_SECRET", "per-boot".to_owned()),
			("OCTARR_ENGINE_URL", "http://127.0.0.1:8080".to_owned()),
			("OCTARR_HOST", "127.0.0.1".to_owned()),
			("OCTARR_PORT", "8081".to_owned()),
		]
	);
}

#[test]
fn the_web_process_gets_what_a_runtime_needs_and_nothing_else_of_the_engine() {
	for passed in [
		"PATH",
		"HOME",
		"TMPDIR",
		"TZ",
		"LANG",
		"LC_ALL",
		"LC_CTYPE",
		"NODE_ENV",
		"SSL_CERT_FILE",
		"SSL_CERT_DIR",
	] {
		assert!(passes_to_web(passed), "{passed}");
	}

	// It keeps no state and decides nothing, so it gets neither the database nor a code to check,
	// no app's credential under whatever name a configuration gives it, and no setting that makes
	// the runtime load code or behave otherwise
	for withheld in [
		"OCTARR_METRICS_TOKEN",
		"OCTARR_SETUP_TOKEN",
		"OCTARR_DATABASE_PATH",
		"OCTARR_CONFIG_DIR",
		"SONARR_API_KEY",
		"TRANSMISSION_PASSWORD",
		"LATER_API_KEY",
		"NODE_OPTIONS",
		"NODE_EXTRA_CA_CERTS",
		"BUN_API_KEY",
		"BUN_CONFIG_REGISTRY",
		"ASTRO_SECRET",
		"LC_SONARR_KEY",
		"LC_MONETARY",
		"path",
		"",
	] {
		assert!(!passes_to_web(withheld), "{withheld}");
	}
}
