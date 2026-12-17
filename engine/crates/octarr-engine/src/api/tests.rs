use std::collections::BTreeSet;
use std::error::Error;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use axum::body::Body;
use http_body_util::BodyExt as _;
use octarr_core::apps::Apps;
use octarr_core::db::{Database, DbOptions, MigrationSet};
use octarr_core::jobs::Job;
use octarr_core::metrics::Registry;
use octarr_core::service::{
	BoxFuture, Context, Head, MountError, NavEntry, Needs, Registrar, Service, Summary,
	SummaryError, SummaryStatus, SummaryThreads,
};
use serde_json::Value;
use tokio::sync::watch;
use tower::ServiceExt as _;

use octarr_core::config::Secret;

use super::*;

#[test]
fn an_address_is_shown_as_its_origin() {
	let cases = [
		("http://sonarr.example:8989", "http://sonarr.example:8989"),
		(
			"http://sonarr.example:8989/sonarr/",
			"http://sonarr.example:8989",
		),
		(
			"https://sonarr.example/base?apikey=x#y",
			"https://sonarr.example",
		),
		(
			"http://someone:hunter2@sonarr.example:8989/",
			"http://sonarr.example:8989",
		),
		("not an address", ""),
	];

	for (address, expected) in cases {
		assert_eq!(origin(address), expected, "{address}");
	}
}

#[test]
fn a_version_is_shown_only_when_it_reads_like_one() {
	assert_eq!(version("4.0.15.2941").as_deref(), Some("4.0.15.2941"));
	assert_eq!(
		version("1.2.3-beta+build_7").as_deref(),
		Some("1.2.3-beta+build_7")
	);
	assert_eq!(version(""), None);
	assert_eq!(version("4.0 <script>"), None);
	assert_eq!(version("4.0\n1"), None);
	assert_eq!(version(&"9".repeat(65)), None);
}

#[test]
fn text_that_holds_the_apps_own_credential_is_not_passed_on() {
	let key = Credential::Key(Secret::new("0123456789abcdef".to_owned()));
	let login = Credential::Login {
		username: "octarr".to_owned(),
		password: Secret::new("the-password".to_owned()),
	};

	assert!(tells(&key, "0123456789abcdef"));
	assert!(tells(&key, "4.0.15-0123456789abcdef"));
	assert!(!tells(&key, "4.0.15.2941"));
	assert!(tells(&login, "expected the-password"));
	assert!(tells(&login, "signed in as octarr"));
	assert!(!tells(&login, "4.0.15.2941"));
	// What a page shows has no control characters: a credential broken up with them is one again
	assert!(tells(&key, "01234567\u{1b}89abcdef"));
	assert!(tells(&login, "the-pass\r\nword"));
	// Nor does a character of no width show, and a reader takes the other case for the same
	assert!(tells(&key, "01234567\u{200b}89abcdef"));
	assert!(tells(&key, "0123456789ABCDEF"));
	assert!(tells(&login, "The-Pass word"));
	assert!(!tells(&Credential::None, ""));
}

#[test]
fn a_credential_is_found_however_unicode_or_the_cut_of_a_long_text_writes_it() {
	let key = Credential::Key(Secret::new("0123456789abcdef".to_owned()));
	let cut = Credential::Key(Secret::new("abc…".to_owned()));
	let accented = Credential::Login {
		username: "renée".to_owned(),
		password: Secret::new("a;b".to_owned()),
	};
	let long = format!("{}abc{}", "x".repeat(SHOWN - 4), "y".repeat(10));

	// The mark a long text is cut with would end such a key for it: the text is cut after `abc`
	assert!(shown(&long).ends_with("abc…"));
	assert!(tells(&cut, &long));
	// Nothing outside ASCII is passed on from an app octarr signs in to: not a letter that shows
	// nothing, not a mark that stands for a semicolon, not an accent written apart
	assert!(tells(&key, "01234567\u{3164}89abcdef"));
	assert!(tells(&accented, "a\u{37e}b"));
	assert!(tells(&accented, "rene\u{301}e"));
	assert!(tells(&accented, "Jellyfin Sérver"));
	assert!(tells(&key, "Jellyfin Sérver"));
	// What is ASCII is passed on unless it holds a credential
	assert!(!tells(&accented, "Jellyfin Server"));
	assert!(tells(&accented, "expected a;b"));
	assert!(!tells(&Credential::None, "Jellyfin Sérver"));
	// What an ordinary app says of itself is passed on
	let hex = Credential::Key(Secret::new("9f8e7d6c5b4a39281706f5e4d3c2b1a0".to_owned()));
	let admin = Credential::Login {
		username: "admin".to_owned(),
		password: Secret::new("correct horse battery staple".to_owned()),
	};
	// A credential with characters outside ASCII is looked for whole: what is left of it without
	// them is not, or a password in another script would hide every version with a `1` in it
	let other_script = Credential::Login {
		username: "пользователь".to_owned(),
		password: Secret::new("正しい馬電池ホチキス1".to_owned()),
	};
	// The Kelvin sign reads as a K, and Unicode holds the two to be the same
	let kelvin = Credential::Key(Secret::new("my\u{212a}ey123".to_owned()));
	// A credential that is the mark of a cut alone is shown by every text that is cut
	let mark = Credential::Key(Secret::new("…".to_owned()));

	for said in [
		"4.0.15.2941",
		"10.11.5",
		"Sonarr",
		"Jellyfin Server",
		"FlareSolverr is ready!",
	] {
		assert!(!tells(&hex, said), "{said}");
		assert!(!tells(&admin, said), "{said}");
		assert!(!tells(&other_script, said), "{said}");
		assert!(!tells(&kelvin, said), "{said}");
		assert!(!tells(&mark, said), "{said}");
	}
	assert!(tells(&kelvin, "found myKey123"));
	assert!(tells(&mark, &long));
}

#[test]
fn text_an_app_sent_loses_its_control_characters_and_its_length() {
	assert_eq!(shown("a\u{1b}[31mred\r\n"), "a[31mred");
	let long = "x".repeat(SHOWN + 10);
	let cut = shown(&long);

	// The mark of the cut counts: nothing shown is longer than the limit
	assert_eq!(cut.chars().count(), SHOWN);
	assert_eq!(cut, format!("{}…", "x".repeat(SHOWN - 1)));
	assert_eq!(shown(&"y".repeat(SHOWN)), "y".repeat(SHOWN));
	assert_eq!(
		shown(&format!("{}\u{7}", "z".repeat(SHOWN))),
		"z".repeat(SHOWN)
	);
}

// ---------- Home while the summaries' threads are held ----------

/// Where a test service's summary waits until the test lets it go. The test waits for it to come
/// in on a channel, which a timeout can give up on; the summary waits on its thread.
struct Hold {
	released: Mutex<bool>,
	changed: Condvar,
	entries: watch::Sender<usize>,
}

impl Hold {
	fn new() -> Self {
		Self {
			released: Mutex::new(false),
			changed: Condvar::new(),
			entries: watch::Sender::new(0),
		}
	}

	/// Comes in, and waits on this thread until let go: a summary that never yields.
	fn enter(&self) {
		self.entries.send_modify(|entries| *entries += 1);
		let mut released = self.released.lock().unwrap_or_else(PoisonError::into_inner);

		while !*released {
			released = self
				.changed
				.wait(released)
				.unwrap_or_else(PoisonError::into_inner);
		}
	}

	async fn entered(&self, times: usize) -> Result<(), watch::error::RecvError> {
		self.entries
			.subscribe()
			.wait_for(|entries| *entries >= times)
			.await
			.map(|_| ())
	}

	fn release(&self) {
		*self.released.lock().unwrap_or_else(PoisonError::into_inner) = true;
		self.changed.notify_all();
	}
}

/// Lets the hold go when dropped, so a test that fails half way leaves no thread waiting.
struct Released(Arc<Hold>);

impl Drop for Released {
	fn drop(&mut self) {
		self.0.release();
	}
}

/// A service whose summary holds its thread until the test lets it go.
struct Stuck {
	id: &'static str,
	hold: Arc<Hold>,
}

impl Service for Stuck {
	fn id(&self) -> &'static str {
		self.id
	}

	fn title(&self) -> &'static str {
		"Stuck"
	}

	fn needs(&self) -> Needs {
		Needs::new()
	}

	fn migrations(&self) -> MigrationSet {
		MigrationSet::new(self.id, &[])
	}

	fn navigation(&self) -> Vec<NavEntry> {
		Vec::new()
	}

	fn routes(&self, _context: &Context) -> Result<Router, MountError> {
		Ok(Router::new().route("/status", get(|| async { "fine" })))
	}

	fn jobs(&self, _context: &Context) -> Result<Vec<Job>, MountError> {
		Ok(Vec::new())
	}

	fn summary<'a>(
		&'a self,
		_context: &'a Context,
		_deadline: Instant,
	) -> BoxFuture<'a, Result<Summary, SummaryError>> {
		let hold = Arc::clone(&self.hold);

		Box::pin(async move {
			hold.enter();
			Ok(Summary::new(SummaryStatus::Ok, "Let go"))
		})
	}
}

/// A directory of its own, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> Result<Self, std::io::Error> {
		static NEXT: AtomicU32 = AtomicU32::new(0);

		let dir = std::env::temp_dir().join(format!(
			"octarr-api-{}-{}",
			std::process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		std::fs::create_dir_all(&dir)?;
		Ok(Self(dir))
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// `work`, or an error after 10 s: a guard for the test alone, which would wait for ever on a
/// runtime whose threads are all held.
async fn bounded<T>(work: impl Future<Output = T>) -> Result<T, tokio::time::error::Elapsed> {
	tokio::time::timeout(Duration::from_secs(10), work).await
}

async fn ask(router: &Router, path: &str) -> Result<(StatusCode, Value), Box<dyn Error>> {
	let response = router
		.clone()
		.oneshot(http::Request::get(path).body(Body::empty())?)
		.await?;
	let status = response.status();
	let bytes = response.into_body().collect().await?.to_bytes();

	Ok((
		status,
		serde_json::from_slice(&bytes)
			.unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned())),
	))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn home_and_a_service_answer_while_every_summary_thread_is_held() -> Result<(), Box<dyn Error>>
{
	let hold = Arc::new(Hold::new());
	let _released = Released(Arc::clone(&hold));
	let scratch = Scratch::new()?;
	let db = Database::open(scratch.0.join("octarr.db"), DbOptions::default()).await?;
	db.migrate(&[]).await?;
	let metrics = Registry::new();
	let mut registrar = Registrar::new();
	for id in ["one", "two"] {
		registrar.register(Stuck {
			id,
			hold: Arc::clone(&hold),
		})?;
	}
	let (services, _) = registrar.mount(&Head {
		db,
		registry: metrics.clone(),
		summaries: SummaryThreads::Own(2),
	})?;
	services.apply(&Apps::new(), &BTreeSet::new());
	let router = services.router().merge(routes(Arc::new(Core {
		registry: Arc::new(AppRegistry::new(&metrics)?),
		services: services.clone(),
	})));

	// A Home that waits for its summaries, which take both of their threads and keep them
	let first = tokio::spawn({
		let services = services.clone();
		async move {
			services
				.summaries(Instant::now() + Duration::from_secs(60))
				.await
		}
	});
	bounded(hold.entered(2)).await??;
	// Home again, through its route, and a service's route, on the one thread that serves requests
	let (home_status, home) = bounded(ask(&router, "/api/v1/core/home")).await??;
	let (status, answer) = bounded(ask(&router, "/api/v1/one/status")).await??;
	hold.release();
	let first = bounded(first).await??;

	assert_eq!(home_status, StatusCode::OK, "{home}");
	for index in 0..2 {
		assert_eq!(
			home["services"][index]["outcome"]["state"], "unavailable",
			"{home}"
		);
	}
	assert_eq!((status, answer), (StatusCode::OK, Value::from("fine")));
	assert!(
		first
			.iter()
			.all(|summary| matches!(summary.outcome, SummaryOutcome::On { .. })),
		"{first:?}"
	);
	Ok(())
}
