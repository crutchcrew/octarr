//! What follows an import, through the whole service: invented libraries served by the mock
//! apps, read by the reconcile pass, followed up by the outcome pass, and every write sent
//! through the action kernel once the owner gave the playbook a mode or approved it. Every
//! name, path and id is made up.

use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::routing::post;
use octarr_core::actions::{
	APPROVE, ActionError, Actor, Answer, DENY, Kernel, Mode, PlaybookMode, Proposal, Target, Via,
};
use octarr_core::events::Events;
use octarr_mocks::bazarr::{self as mock_bazarr, BazarrState, MockBazarr, Offer};
use octarr_mocks::jellyfin::{self as mock_jellyfin, JellyfinState, MockJellyfin};
use octarr_mocks::seerr::{self as mock_seerr, MockSeerr, SeerrState};
use octarr_tentacles::bazarr::{self, Bazarr};
use octarr_tentacles::jellyfin::{self, Jellyfin};
use octarr_tentacles::seerr::{self, Seerr};

use super::*;
use crate::playbooks::followup::settings::{HookTarget, LocalFolder, OutcomeSettings, hook_url};
use crate::playbooks::followup::{
	BAZARR_SEARCH, JELLYFIN_GUIDE_COVERS, JELLYFIN_IMAGES, JELLYFIN_REFRESH, MERGE_IMPORT,
	MERGE_RETIRE, OUTCOMES_JOB,
};
use crate::settings::Settings;

const SHOW: &str = "/media/shows/Lantern Bay";

/// Where the arr and the media server both keep episode `number` of the first season.
fn path(number: i64) -> String {
	format!("{SHOW}/Season 01/Lantern Bay - S01E{number:02}.mkv")
}

/// The file of episode `number`, its first audio track in `audio`.
fn file(id: i64, series: i64, number: i64, audio: &str) -> Value {
	let mut file = mock::episode_file(id, series, 1);
	file["path"] = json!(path(number));
	file["relativePath"] = json!(format!("Season 01/Lantern Bay - S01E{number:02}.mkv"));
	file["mediaInfo"]["audioLanguages"] = json!(audio);
	file["mediaInfo"]["subtitles"] = json!(if audio == "eng" { "eng" } else { "" });
	file
}

/// One series of four episodes, the ones in `with_files` on disk.
fn sonarr(with_files: &[i64]) -> SonarrState {
	let mut state = SonarrState::new(KEY);
	let mut show = mock::series(1, "Lantern Bay");
	show["path"] = json!(SHOW);
	state.series = vec![show];
	for number in 1..=4 {
		let file_id = with_files.contains(&number).then_some(500 + number);
		state
			.episodes
			.push(mock::episode(100 + number, 1, 1, number, file_id));
		if let Some(id) = file_id {
			state.episode_files.push(file(id, 1, number, "eng"));
		}
	}
	state
}

/// The media server's id of episode `number`.
fn item(number: i64) -> String {
	mock_jellyfin::id(220 + u64::try_from(number).unwrap_or_default())
}

/// A media server that lists the episodes in `numbers`.
fn jellyfin(numbers: &[i64]) -> JellyfinState {
	let mut state = JellyfinState::new(KEY);
	state.queues_refreshes = true;
	let (shows, folder) = (mock_jellyfin::id(2), mock_jellyfin::id(12));
	let show = mock_jellyfin::series(&mock_jellyfin::id(201), &folder, "Lantern Bay", 7001);
	let season = mock_jellyfin::season(&mock_jellyfin::id(211), &show, 1);
	state.virtual_folders = vec![mock_jellyfin::virtual_folder(
		&shows,
		"Invented Shows",
		"tvshows",
		"/media/shows",
	)];
	state.items = vec![
		mock_jellyfin::folder(&folder, &shows, "/media/shows"),
		show,
		season.clone(),
	];
	for number in numbers {
		state
			.items
			.push(mock_jellyfin::episode(&item(*number), &season, *number));
	}
	state
}

/// The healer with a kernel that can be given modes and answered, over every app it follows
/// imports up in.
struct Stack {
	_dir: Scratch,
	db: Database,
	kernel: Kernel,
	jobs: Vec<Job>,
	router: Router,
	sonarr: MockSonarr,
	jellyfin: MockJellyfin,
	bazarr: MockBazarr,
	seerr: MockSeerr,
	/// The job clock: each pass runs two hours after the last, so every read is a full one.
	clock: Arc<AtomicI64>,
}

impl Stack {
	async fn start(
		name: &str,
		sonarr: SonarrState,
		jellyfin: JellyfinState,
		outcomes: OutcomeSettings,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let dir = Scratch::new(name)?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let kernel = Kernel::new(db.clone(), Events::new(0));
		let mut registrar = Registrar::new().with_actions(kernel.clone());
		registrar.register(Healer::with_outcomes(Settings::default(), outcomes))?;
		db.migrate(&registrar.migrations()).await?;
		let (services, jobs) = registrar.mount(&Head {
			db: db.clone(),
			registry: Registry::new(),
			summaries: SummaryThreads::Caller,
		})?;
		let router = services.router();

		let sonarr = mock::start(sonarr).await?;
		let jellyfin = mock_jellyfin::start(jellyfin).await?;
		let mut subtitles = BazarrState::new(KEY);
		for number in 1..=4 {
			let mut episode = mock_bazarr::episode(1, 100 + number, 1, number, "An Episode");
			episode["path"] = json!(path(number));
			subtitles.episodes.push(episode);
		}
		let bazarr = mock_bazarr::start(subtitles).await?;
		let seerr = mock_seerr::start(SeerrState::new(KEY)).await?;

		let connector = Connector::new()?;
		let apps = Apps::new()
			.with(
				"sonarr",
				Arc::new(Sonarr::new(
					&connector,
					"sonarr",
					Sonarr::settings(&sonarr.url(), Secret::new(KEY))?,
					Options {
						queue_ttl: Duration::ZERO,
						library_ttl: Duration::ZERO,
						..Options::default()
					},
				)),
			)
			.with(
				"jellyfin",
				Arc::new(Jellyfin::new(
					&connector,
					"jellyfin",
					Jellyfin::settings(&jellyfin.url(), Secret::new(KEY))?,
					jellyfin::Options {
						libraries_ttl: Duration::ZERO,
						users_ttl: Duration::ZERO,
						items_ttl: Duration::ZERO,
						..jellyfin::Options::default()
					},
				)),
			)
			.with(
				"bazarr",
				Arc::new(Bazarr::new(
					&connector,
					"bazarr",
					Bazarr::settings(&bazarr.url(), Secret::new(KEY))?,
					bazarr::Options {
						wanted_ttl: Duration::ZERO,
						subtitles_ttl: Duration::ZERO,
						..bazarr::Options::default()
					},
				)),
			)
			.with(
				"seerr",
				Arc::new(Seerr::new(
					&connector,
					"seerr",
					Seerr::settings(&seerr.url(), Secret::new(KEY))?,
					seerr::Options {
						requests_ttl: Duration::ZERO,
						..seerr::Options::default()
					},
				)),
			);
		services.apply(&apps, &BTreeSet::new());

		Ok(Self {
			_dir: dir,
			db,
			kernel,
			jobs,
			router,
			sonarr,
			jellyfin,
			bazarr,
			seerr,
			clock: Arc::new(AtomicI64::new(octarr_core::db::unix_ms())),
		})
	}

	/// Lets the kernel run what it is given: auto overall, and auto for each of `playbooks`.
	async fn enable(&self, playbooks: &[&str]) -> TestResult {
		let owner = Actor::user("owner");
		self.kernel.set_mode(Mode::Auto, &owner).await?;
		for playbook in playbooks {
			self.kernel
				.set_playbook_mode(ID, Some(playbook), Some(PlaybookMode::Auto), &owner)
				.await?;
		}
		Ok(())
	}

	async fn run(&self, name: &str) -> TestResult {
		let job = self
			.jobs
			.iter()
			.find(|job| job.name() == name)
			.ok_or("no such job")?;
		let clock = Arc::clone(&self.clock);
		job.run_now(JobContext::detached_at(move || {
			clock.load(Ordering::Relaxed)
		}))
		.await?;
		Ok(())
	}

	/// A reconcile pass and the outcome pass after it, then two hours on.
	async fn pass(&self) -> TestResult {
		self.run(RECONCILE_JOB).await?;
		self.run(OUTCOMES_JOB).await?;
		self.clock.fetch_add(2 * 60 * 60 * 1000, Ordering::Relaxed);
		Ok(())
	}

	async fn get(&self, path: &str) -> Result<Value, Box<dyn std::error::Error>> {
		let response = self
			.router
			.clone()
			.oneshot(Request::get(path).body(Body::empty())?)
			.await?;
		if !response.status().is_success() {
			return Err(format!("{path} answered {}", response.status()).into());
		}
		let body = to_bytes(response.into_body(), 16 << 20).await?;

		Ok(serde_json::from_slice(&body)?)
	}

	/// What the healer recorded of its last proposal of `playbook`.
	async fn proposed(
		&self,
		playbook: &'static str,
	) -> Result<Vec<String>, Box<dyn std::error::Error>> {
		Ok(self
			.db
			.read(move |connection| {
				let mut statement = connection.prepare(
					"SELECT result FROM healer_outcome_proposals WHERE playbook = ?1 ORDER BY target",
				)?;
				let rows = statement.query_map([playbook], |row| row.get::<_, String>(0))?;
				Ok::<_, DbError>(rows.collect::<Result<Vec<_>, _>>()?)
			})
			.await?)
	}

	/// Approves the one open decision of `playbook`, confirmed, as the owner on the page.
	async fn approve(&self, playbook: &str) -> TestResult {
		let open = self.kernel.decisions().await?.open;
		let decision = open
			.iter()
			.find(|decision| decision.playbook == playbook)
			.ok_or_else(|| format!("no open decision of {playbook}"))?;
		self.kernel
			.answer(
				&decision.id,
				Answer {
					choice: APPROVE.to_owned(),
					remember: None,
					confirmed: true,
					via: Via::Page,
				},
				Actor::user("owner"),
			)
			.await?;
		Ok(())
	}

	async fn finish(self) -> TestResult {
		self.db.close().await?;
		Ok(())
	}
}

#[tokio::test]
async fn a_request_is_followed_from_the_request_app_to_a_complete_series() -> TestResult {
	let stack = Stack::start(
		"timeline",
		sonarr(&[1, 2, 3]),
		jellyfin(&[1, 2, 3]),
		OutcomeSettings::default(),
	)
	.await?;
	{
		let mut seerr = stack.seerr.state();
		let mut media = mock_seerr::media(1, "tv", 7001, 3);
		media["tvdbId"] = json!(900_001);
		let mut request = mock_seerr::request(7, &media, &mock_seerr::user(1, "someone"), 2);
		request["createdAt"] = json!("2024-01-05T10:00:00.000Z");
		request["updatedAt"] = json!("2024-01-05T10:30:00.000Z");
		seerr.requests = vec![request];
		seerr.media = vec![media];
	}

	// Three of four episodes are in: under way, not complete
	stack.pass().await?;
	let before = stack.get("/api/v1/healer/timeline").await?;
	// The last one comes in, and shows in the media server
	{
		let mut sonarr = stack.sonarr.state();
		if let Some(episode) = sonarr.episodes.iter_mut().find(|one| one["id"] == 104) {
			episode["hasFile"] = json!(true);
			episode["episodeFileId"] = json!(504);
		}
		sonarr.episode_files.push(file(504, 1, 4, "eng"));
	}
	{
		let mut media = stack.jellyfin.state();
		let season = media
			.items
			.iter()
			.find(|one| one["Type"] == "Season")
			.cloned()
			.ok_or("a season")?;
		media
			.items
			.push(mock_jellyfin::episode(&item(4), &season, 4));
	}
	stack.pass().await?;
	let after = stack.get("/api/v1/healer/timeline").await?;

	let request = &after["requests"][0];
	let stamp = |stage: &str| {
		request["stages"]
			.as_array()
			.and_then(|stages| stages.iter().find(|one| one["stage"] == stage))
			.and_then(|one| one["at"].as_i64())
	};
	assert_eq!(before["requests"][0]["request"], 7);
	assert_ne!(before["requests"][0]["stage"], "complete");
	assert_eq!(request["title"], "Lantern Bay");
	assert_eq!(request["mediaType"], "tv");
	assert_eq!(request["stage"], "complete");
	assert_eq!(request["ending"], Value::Null);
	// Requested when the request app says, and each later stage stamped as it was reached
	assert_eq!(stamp("requested"), Some(1_704_448_800_000));
	assert!(stamp("approved").is_some());
	assert!(stamp("complete").is_some_and(|at| at > 1_704_448_800_000));
	assert!(stamp("in_library") <= stamp("complete"));
	stack.finish().await
}

#[tokio::test]
async fn a_file_the_media_server_does_not_list_is_refreshed_and_then_listed() -> TestResult {
	let mut media = jellyfin(&[1, 2, 3]);
	media.hide(&path(2));
	let stack = Stack::start(
		"presence",
		sonarr(&[1, 2, 3]),
		media,
		OutcomeSettings::default(),
	)
	.await?;
	stack.enable(&[JELLYFIN_REFRESH]).await?;

	stack.pass().await?;
	let found = stack.get("/api/v1/healer/outcomes").await?;
	stack.pass().await?;
	let after = stack.get("/api/v1/healer/outcomes").await?;

	let kinds = |answer: &Value| -> Vec<String> {
		answer["findings"]
			.as_array()
			.map_or_else(Vec::new, |findings| {
				findings
					.iter()
					.filter_map(|finding| finding["kind"].as_str().map(str::to_owned))
					.collect()
			})
	};
	assert_eq!(kinds(&found), ["not_in_media_server"]);
	assert_eq!(stack.proposed(JELLYFIN_REFRESH).await?, ["succeeded"]);
	assert_eq!(stack.jellyfin.state().hidden, Vec::<Value>::new());
	assert_eq!(kinds(&after), Vec::<String>::new());
	assert_eq!(after["mediaOutage"], Value::Null);
	stack.finish().await
}

#[tokio::test]
async fn an_upgrade_that_lost_its_artwork_gets_one_image_refresh_and_keeps_its_title() -> TestResult
{
	let stack = Stack::start(
		"upgrade",
		sonarr(&[1, 2]),
		jellyfin(&[1, 2]),
		OutcomeSettings::default(),
	)
	.await?;
	stack.enable(&[JELLYFIN_REFRESH, JELLYFIN_IMAGES]).await?;
	stack.pass().await?;

	// A better copy of the second episode replaces the first, and its artwork goes with it
	{
		let mut sonarr = stack.sonarr.state();
		sonarr.episode_files.retain(|one| one["id"] != 502);
		sonarr.episode_files.push(file(602, 1, 2, "eng"));
		if let Some(episode) = sonarr.episodes.iter_mut().find(|one| one["id"] == 102) {
			episode["episodeFileId"] = json!(602);
		}
	}
	assert!(stack.jellyfin.state().drop_primary_image(&item(2)));
	stack.pass().await?;

	let (name, image) = {
		let media = stack.jellyfin.state();
		let episode = media
			.items
			.iter()
			.find(|one| one["Id"] == json!(item(2)))
			.ok_or("the episode")?;
		(
			episode["Name"].clone(),
			episode["ImageTags"]["Primary"].clone(),
		)
	};
	let refreshes: Vec<String> = stack
		.jellyfin
		.writes()
		.iter()
		.filter(|write| write.path.contains("/Refresh"))
		.map(|write| write.path.clone())
		.collect();
	assert_eq!(stack.proposed(JELLYFIN_IMAGES).await?, ["succeeded"]);
	assert_eq!(name, "Example Episode 2");
	assert!(image.is_string());
	assert_eq!(refreshes, [format!("/Items/{}/Refresh", item(2))]);
	stack.finish().await
}

/// The id of an airing in the guide.
fn airing(number: u64) -> String {
	mock_jellyfin::id(9100 + number)
}

/// The media server of [`jellyfin`] with an airing in its guide, without a picture, for each of
/// `episodes`.
fn guide(numbers: &[i64], episodes: &[i64]) -> JellyfinState {
	let mut state = jellyfin(numbers);
	for (airs, number) in (1..).zip(episodes) {
		state.items.push(mock_jellyfin::programme(
			&airing(airs),
			"Lantern Bay",
			1,
			*number,
			&format!("Example Episode {number}"),
		));
	}
	state
}

/// The paths of the pictures the media server was given, in order.
fn pictures(stack: &Stack) -> Vec<String> {
	stack
		.jellyfin
		.writes()
		.iter()
		.filter(|write| write.path.ends_with("/Images/Primary"))
		.map(|write| write.path.clone())
		.collect()
}

#[tokio::test]
async fn an_airing_without_a_picture_gets_its_episodes_cover_and_gets_it_back_when_lost()
-> TestResult {
	let mut media = guide(&[1, 2], &[2, 1]);
	// The guide's source gave the second airing a picture of its own
	if let Some(own) = media.items.iter_mut().find(|one| one["Id"] == airing(2)) {
		own["ImageTags"] = json!({ "Primary": "its own" });
	}
	let stack = Stack::start("guide", sonarr(&[1, 2]), media, OutcomeSettings::default()).await?;
	stack.enable(&[JELLYFIN_GUIDE_COVERS]).await?;
	let given = format!("/Items/{}/Images/Primary", airing(1));

	stack.pass().await?;
	stack.pass().await?;

	assert_eq!(pictures(&stack), std::slice::from_ref(&given));
	assert_eq!(
		stack.jellyfin.state().given_images,
		[(airing(1), mock_jellyfin::picture_of(&item(2)))].into()
	);
	assert_eq!(stack.proposed(JELLYFIN_GUIDE_COVERS).await?, ["succeeded"]);

	// The guide changed what it says of the airing, and the media server dropped the picture:
	// it comes back, but not before the wait is over
	stack.jellyfin.state().drop_primary_image(&airing(1));
	stack.pass().await?;
	assert_eq!(pictures(&stack).len(), 1);
	stack.pass().await?;
	assert_eq!(pictures(&stack), [given.clone(), given]);
	stack.finish().await
}

#[tokio::test]
async fn a_guide_full_of_bare_airings_is_covered_a_few_a_pass_and_only_once_allowed() -> TestResult
{
	let media = guide(&[1, 2], &[1, 2, 1, 2, 1, 2]);
	let stack = Stack::start(
		"guide-cap",
		sonarr(&[1, 2]),
		media,
		OutcomeSettings::default(),
	)
	.await?;

	// Observing: what it would do is recorded and nothing is sent
	stack.pass().await?;
	assert_eq!(
		stack.proposed(JELLYFIN_GUIDE_COVERS).await?,
		["shadow", "shadow", "shadow", "shadow"]
	);
	assert_eq!(pictures(&stack), Vec::<String>::new());

	// Allowed: the two that wait come first, then the ones it only watched, once their wait is over
	stack.enable(&[JELLYFIN_GUIDE_COVERS]).await?;
	stack.pass().await?;
	assert_eq!(pictures(&stack).len(), 2);
	stack.pass().await?;
	stack.pass().await?;
	assert_eq!(pictures(&stack).len(), 6);
	stack.finish().await
}

#[tokio::test]
async fn an_episode_that_never_had_a_picture_gets_an_image_refresh_without_an_upgrade() -> TestResult
{
	let mut media = guide(&[1, 2], &[1]);
	assert!(media.drop_primary_image(&item(1)));
	let stack = Stack::start("bare", sonarr(&[1, 2]), media, OutcomeSettings::default()).await?;
	stack
		.enable(&[JELLYFIN_IMAGES, JELLYFIN_GUIDE_COVERS])
		.await?;

	// First the episode gets its cover, and once it has one its airing does
	stack.pass().await?;
	assert_eq!(stack.proposed(JELLYFIN_IMAGES).await?, ["succeeded"]);
	assert_eq!(pictures(&stack), Vec::<String>::new());
	stack.pass().await?;

	assert_eq!(
		pictures(&stack),
		[format!("/Items/{}/Images/Primary", airing(1))]
	);
	stack.finish().await
}

/// What the hook was posted: the authorization header, the import's id and the body, in order.
type Posted = Arc<Mutex<Vec<(Option<String>, Option<String>, Value)>>>;

/// A listener on this machine that keeps what it is posted, and answers 503 to the first
/// `failures` posts.
async fn hook_listener(failures: usize) -> Result<(String, Posted), Box<dyn std::error::Error>> {
	let seen: Posted = Arc::default();
	let kept = Arc::clone(&seen);
	let app = Router::new().route(
		"/imported",
		post(move |headers: axum::http::HeaderMap, body: String| {
			let kept = Arc::clone(&kept);
			async move {
				let header = |name: &str| {
					headers
						.get(name)
						.and_then(|value| value.to_str().ok())
						.map(str::to_owned)
				};
				let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
				kept.push((
					header("authorization"),
					header("idempotency-key"),
					serde_json::from_str(&body).unwrap_or_default(),
				));
				if kept.len() <= failures {
					StatusCode::SERVICE_UNAVAILABLE
				} else {
					StatusCode::NO_CONTENT
				}
			}
		}),
	);
	let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let address = socket.local_addr()?;
	tokio::spawn(async move { axum::serve(socket, app).await });

	Ok((format!("http://{address}/imported"), seen))
}

/// Lays out episode `number` under `library`, as the arr's folder is seen from here.
fn write_episode(library: &std::path::Path, number: i64) -> std::io::Result<()> {
	let local = library.join(path(number).trim_start_matches("/media/shows/"));
	if let Some(parent) = local.parent() {
		std::fs::create_dir_all(parent)?;
	}
	std::fs::write(local, b"an invented episode")
}

/// The third episode comes in.
fn import_third(stack: &Stack) {
	let mut sonarr = stack.sonarr.state();
	if let Some(episode) = sonarr.episodes.iter_mut().find(|one| one["id"] == 103) {
		episode["hasFile"] = json!(true);
		episode["episodeFileId"] = json!(503);
	}
	sonarr.episode_files.push(file(503, 1, 3, "eng"));
}

/// One delivery the hook owes: its id, status, tries and whether the listener took it.
type Delivery = (String, String, i64, bool);

/// Every delivery the hook owes for the third episode, oldest first.
async fn hook_rows(stack: &Stack) -> Result<Vec<Delivery>, Box<dyn std::error::Error>> {
	Ok(stack
		.db
		.read(|connection| {
			let mut statement = connection.prepare(
				"SELECT key, status, attempts, accepted_at IS NOT NULL FROM healer_import_hooks
				WHERE kind = 'episode' AND owner_id = 103 ORDER BY created_at, key",
			)?;
			let rows = statement.query_map([], |row| {
				Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
			})?;
			Ok::<_, DbError>(rows.collect::<Result<Vec<_>, _>>()?)
		})
		.await?)
}

/// The hook's one delivery for the third episode's import.
async fn hook_row(stack: &Stack) -> Result<Delivery, Box<dyn std::error::Error>> {
	let mut rows = hook_rows(stack).await?;
	let row = rows.pop().ok_or("no delivery of the third episode")?;
	assert_eq!(rows.len(), 0);
	Ok(row)
}

#[tokio::test]
async fn an_import_the_hook_refused_is_retried_with_its_id_and_never_sent_again_once_taken()
-> TestResult {
	let (url, posted) = hook_listener(1).await?;
	let library = Scratch::new("retries-library")?;
	write_episode(&library.0, 3)?;
	let settings = OutcomeSettings {
		hook: Some(HookTarget {
			url: hook_url(&url)?,
			token: None,
		}),
		library_paths: vec![LocalFolder {
			arr: "/media/shows".to_owned(),
			local: library.0.clone(),
		}],
		..OutcomeSettings::default()
	};
	let stack = Stack::start("retries", sonarr(&[1, 2]), jellyfin(&[1, 2, 3]), settings).await?;

	stack.pass().await?;
	import_third(&stack);
	stack.pass().await?;
	let refused = hook_row(&stack).await?;
	stack.pass().await?;
	let taken = hook_row(&stack).await?;
	stack.pass().await?;
	stack.pass().await?;
	let after = hook_row(&stack).await?;

	let posted = posted
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.clone();
	assert_eq!(refused.1, "refused 503");
	assert_eq!(refused.2, 1);
	assert!(!refused.3);
	assert_eq!(taken.1, "sent");
	assert_eq!(taken.2, 2);
	assert!(taken.3);
	// Two tries, both with the import's own id, and none once the listener took it
	assert_eq!(posted.len(), 2);
	assert_eq!(posted[0].1.as_deref(), Some(refused.0.as_str()));
	assert_eq!(posted[1].1.as_deref(), Some(refused.0.as_str()));
	assert_eq!(after, taken);
	stack.finish().await
}

#[tokio::test]
async fn a_refused_import_is_still_retried_with_its_own_id_after_a_newer_one_of_the_same_episode()
-> TestResult {
	let (url, posted) = hook_listener(1).await?;
	let library = Scratch::new("outbox-library")?;
	write_episode(&library.0, 3)?;
	let settings = OutcomeSettings {
		hook: Some(HookTarget {
			url: hook_url(&url)?,
			token: None,
		}),
		library_paths: vec![LocalFolder {
			arr: "/media/shows".to_owned(),
			local: library.0.clone(),
		}],
		..OutcomeSettings::default()
	};
	let stack = Stack::start("outbox", sonarr(&[1, 2]), jellyfin(&[1, 2, 3]), settings).await?;
	stack.pass().await?;
	import_third(&stack);
	stack.pass().await?;
	// A better copy of the same episode replaces the first before the hook is retried
	{
		let mut sonarr = stack.sonarr.state();
		sonarr.episode_files.retain(|file| file["id"] != 503);
		sonarr.episode_files.push(file(513, 1, 3, "eng"));
		if let Some(episode) = sonarr.episodes.iter_mut().find(|one| one["id"] == 103) {
			episode["episodeFileId"] = json!(513);
		}
	}

	stack.pass().await?;
	stack.pass().await?;

	let rows = hook_rows(&stack).await?;
	let posted = posted
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.clone();
	let keys: Vec<_> = posted.iter().map(|post| post.1.clone()).collect();
	assert_eq!(rows.len(), 2, "{rows:?}");
	let (first, newer) = (&rows[0], &rows[1]);
	assert_ne!(first.0, newer.0);
	assert_eq!((first.1.as_str(), first.2, first.3), ("sent", 2, true));
	assert_eq!((newer.1.as_str(), newer.2, newer.3), ("sent", 1, true));
	assert_eq!(
		keys,
		[
			Some(first.0.clone()),
			Some(first.0.clone()),
			Some(newer.0.clone())
		]
	);
	stack.finish().await
}

#[tokio::test]
async fn an_import_is_not_kept_as_seen_when_its_post_could_not_be_queued() -> TestResult {
	let (url, posted) = hook_listener(0).await?;
	let library = Scratch::new("outbox-atomic-library")?;
	write_episode(&library.0, 3)?;
	let settings = OutcomeSettings {
		hook: Some(HookTarget {
			url: hook_url(&url)?,
			token: None,
		}),
		library_paths: vec![LocalFolder {
			arr: "/media/shows".to_owned(),
			local: library.0.clone(),
		}],
		..OutcomeSettings::default()
	};
	let stack = Stack::start(
		"outbox-atomic",
		sonarr(&[1, 2]),
		jellyfin(&[1, 2, 3]),
		settings,
	)
	.await?;
	stack.pass().await?;
	import_third(&stack);
	// The outbox refuses every post for one pass
	stack
		.db
		.write(|tx| {
			tx.execute_batch(
				"CREATE TRIGGER healer_import_hooks_refused BEFORE INSERT ON healer_import_hooks
				BEGIN SELECT RAISE(ABORT, 'the outbox is out of order'); END",
			)?;
			Ok::<_, DbError>(())
		})
		.await?;

	let failed = stack.pass().await;
	let seen_then = third_seen(&stack).await?;
	stack
		.db
		.write(|tx| {
			tx.execute_batch("DROP TRIGGER healer_import_hooks_refused")?;
			Ok::<_, DbError>(())
		})
		.await?;
	stack.pass().await?;

	let row = hook_row(&stack).await?;
	assert!(failed.is_err());
	assert!(!seen_then);
	assert!(third_seen(&stack).await?);
	assert_eq!((row.1.as_str(), row.2, row.3), ("sent", 1, true));
	assert_eq!(
		posted.lock().unwrap_or_else(PoisonError::into_inner).len(),
		1
	);
	stack.finish().await
}

/// Whether the third episode's import is on record as seen.
async fn third_seen(stack: &Stack) -> Result<bool, Box<dyn std::error::Error>> {
	Ok(stack
		.db
		.read(|connection| {
			Ok::<_, DbError>(connection.query_row(
				"SELECT EXISTS (SELECT 1 FROM healer_outcome_files
				WHERE kind = 'episode' AND owner_id = 103)",
				[],
				|row| row.get(0),
			)?)
		})
		.await?)
}

#[tokio::test]
async fn an_import_whose_file_leads_out_of_its_library_folder_is_never_posted() -> TestResult {
	let (url, posted) = hook_listener(0).await?;
	let library = Scratch::new("escape-library")?;
	let outside = Scratch::new("escape-outside")?;
	std::fs::write(outside.0.join("elsewhere.mkv"), b"not the library's")?;
	let local = library.0.join(path(3).trim_start_matches("/media/shows/"));
	if let Some(parent) = local.parent() {
		std::fs::create_dir_all(parent)?;
	}
	std::os::unix::fs::symlink(outside.0.join("elsewhere.mkv"), &local)?;
	let settings = OutcomeSettings {
		hook: Some(HookTarget {
			url: hook_url(&url)?,
			token: None,
		}),
		library_paths: vec![LocalFolder {
			arr: "/media/shows".to_owned(),
			local: library.0.clone(),
		}],
		..OutcomeSettings::default()
	};
	let stack = Stack::start("escape", sonarr(&[1, 2]), jellyfin(&[1, 2, 3]), settings).await?;

	stack.pass().await?;
	import_third(&stack);
	stack.pass().await?;
	let row = hook_row(&stack).await?;

	assert_eq!(
		posted.lock().unwrap_or_else(PoisonError::into_inner).len(),
		0
	);
	assert_eq!(row.1, "not sent: the file leads out of its library folder");
	assert_eq!(row.2, 0);
	stack.finish().await
}

#[tokio::test]
async fn a_new_import_reaches_the_hook_and_a_foreign_track_without_subtitles_is_flagged()
-> TestResult {
	let (url, posted) = hook_listener(0).await?;
	let library = Scratch::new("imports-library")?;
	write_episode(&library.0, 3)?;
	let settings = OutcomeSettings {
		hook: Some(HookTarget {
			url: hook_url(&url)?,
			token: Some(octarr_core::config::Secret::new("hook-token".to_owned())),
		}),
		library_paths: vec![LocalFolder {
			arr: "/media/shows".to_owned(),
			local: library.0.clone(),
		}],
		..OutcomeSettings::default()
	};
	let stack = Stack::start("imports", sonarr(&[1, 2]), jellyfin(&[1, 2, 3]), settings).await?;
	stack.enable(&[BAZARR_SEARCH]).await?;
	stack.bazarr.state().offer(Offer::Episode(103), "en");

	// The library as it was is the baseline: nothing in it is posted
	stack.pass().await?;
	let baseline = posted.lock().unwrap_or_else(PoisonError::into_inner).len();
	// The third episode comes in with Japanese audio and no subtitles
	{
		let mut sonarr = stack.sonarr.state();
		if let Some(episode) = sonarr.episodes.iter_mut().find(|one| one["id"] == 103) {
			episode["hasFile"] = json!(true);
			episode["episodeFileId"] = json!(503);
		}
		sonarr.episode_files.push(file(503, 1, 3, "jpn"));
	}
	stack.pass().await?;
	let outcomes = stack.get("/api/v1/healer/outcomes").await?;

	let posted = posted
		.lock()
		.unwrap_or_else(PoisonError::into_inner)
		.clone();
	assert_eq!(baseline, 0);
	assert_eq!(posted.len(), 1);
	assert_eq!(posted[0].0.as_deref(), Some("Bearer hook-token"));
	assert_eq!(posted[0].2["path"], path(3));
	let flagged: Vec<&Value> = outcomes["findings"]
		.as_array()
		.map_or_else(Vec::new, |findings| {
			findings
				.iter()
				.filter(|finding| finding["kind"] == "file_check")
				.collect()
		});
	assert_eq!(flagged.len(), 1);
	assert_eq!(flagged[0]["path"], path(3));
	assert!(
		flagged[0]["message"]
			.as_str()
			.is_some_and(|message| message.contains("jpn") && message.contains("eng"))
	);
	assert_eq!(stack.proposed(BAZARR_SEARCH).await?, ["succeeded"]);
	stack.finish().await
}

/// The show, and its old entry removed upstream holding the two episodes the survivor lacks.
fn merge_library() -> Result<SonarrState, Box<dyn std::error::Error>> {
	let mut library = sonarr(&[1, 2]);
	// The old entry of the same show, removed upstream, holds the episodes the survivor lacks
	let mut old = mock::series(2, "Lantern Bay Archive");
	old["status"] = json!("deleted");
	old["path"] = json!("/media/shows/Lantern Bay Archive");
	old["imdbId"] = library.series[0]["imdbId"].clone();
	library.series.push(old);
	for (id, number) in [(203, 3), (204, 4)] {
		let ours = library
			.episodes
			.iter()
			.find(|one| one["id"] == 100 + number)
			.cloned()
			.ok_or("an episode")?;
		let mut theirs = mock::episode(id, 2, 1, number - 2, Some(600 + number));
		theirs["title"] = ours["title"].clone();
		theirs["airDate"] = ours["airDate"].clone();
		theirs["airDateUtc"] = ours["airDateUtc"].clone();
		library.episodes.push(theirs);
		let mut on_disk = file(600 + number, 2, number, "eng");
		on_disk["path"] = json!(format!(
			"/media/shows/Lantern Bay Archive/Season 01/Lantern Bay Archive - S01E{:02}.mkv",
			number - 2
		));
		library.episode_files.push(on_disk);
	}
	Ok(library)
}

/// An answer of `choice` to the decision `id`, confirmed.
fn answer(choice: &str, via: Via) -> Answer {
	Answer {
		choice: choice.to_owned(),
		remember: None,
		confirmed: true,
		via,
	}
}

#[tokio::test]
async fn a_merge_takes_no_files_from_outside_and_no_approval_but_the_owners_on_the_page()
-> TestResult {
	let stack = Stack::start(
		"merge-guarded",
		merge_library()?,
		jellyfin(&[1, 2]),
		OutcomeSettings::default(),
	)
	.await?;
	stack.enable(&[MERGE_IMPORT]).await?;
	stack.pass().await?;
	let forged = || {
		Proposal::new(
			MERGE_IMPORT,
			Target::new(octarr_tentacles::sonarr::target::SERIES, "1"),
			"Import a file from elsewhere",
		)
		.params(json!({
			"app": "sonarr",
			"survivor": 1,
			"source": 2,
			"files": [{ "path": "/media/elsewhere/Other - S01E03.mkv", "episode": 103 }],
		}))
	};
	let decision = stack
		.kernel
		.decisions()
		.await?
		.open
		.into_iter()
		.find(|one| one.playbook == MERGE_IMPORT)
		.ok_or("no merge decision")?;

	// No token, person or agent proposes the playbook: only the healer does
	let by_token = stack
		.kernel
		.propose(ID, forged(), Actor::token("t1", "an-agent"))
		.await;
	let by_person = stack
		.kernel
		.propose(ID, forged(), Actor::user("owner"))
		.await;
	// The healer's own decision is approved by the owner on the page, never by a token or the API
	let token_approval = stack
		.kernel
		.answer(
			&decision.id,
			answer(APPROVE, Via::Api),
			Actor::token("t1", "an-agent"),
		)
		.await;
	let api_approval = stack
		.kernel
		.answer(
			&decision.id,
			answer(APPROVE, Via::Api),
			Actor::user("owner"),
		)
		.await;
	// A plan the healer did not write is refused before anything is sent, even approved
	stack
		.kernel
		.answer(&decision.id, answer(DENY, Via::Page), Actor::user("owner"))
		.await?;
	stack
		.kernel
		.propose(ID, forged(), Actor::playbook())
		.await?;
	stack.approve(MERGE_IMPORT).await?;

	assert!(matches!(
		by_token,
		Err(ActionError::Forbidden("service_only", _))
	));
	assert!(matches!(
		by_person,
		Err(ActionError::Forbidden("service_only", _))
	));
	assert!(matches!(
		token_approval,
		Err(ActionError::Forbidden("page_only", _))
	));
	assert!(matches!(
		api_approval,
		Err(ActionError::Forbidden("page_only", _))
	));
	assert_eq!(stack.sonarr.state().imported.len(), 0);
	stack.finish().await
}

#[tokio::test]
async fn a_merge_is_prepared_approved_and_leaves_the_survivor_complete_with_no_file_deleted()
-> TestResult {
	let stack = Stack::start(
		"merge",
		merge_library()?,
		jellyfin(&[1, 2]),
		OutcomeSettings::default(),
	)
	.await?;
	stack.enable(&[MERGE_IMPORT, MERGE_RETIRE]).await?;

	stack.pass().await?;
	let prepared = stack.get("/api/v1/healer/merges").await?;
	stack.approve(MERGE_IMPORT).await?;
	let approved = stack.get("/api/v1/healer/merges").await?;
	stack.pass().await?;
	stack.approve(MERGE_RETIRE).await?;
	stack.pass().await?;

	let merge = &prepared["merges"][0];
	assert_eq!(merge["survivor"]["id"], 1);
	assert_eq!(merge["source"]["id"], 2);
	assert_eq!(merge["suppressed"], json!([103, 104]));
	assert_eq!(merge["completesSurvivor"], true);
	assert_eq!(merge["deletesFiles"], false);
	assert_eq!(merge["status"], "prepared");
	assert_eq!(merge["proposal"], "needs_decision");
	// Approved, the page shows it carried out, not still waiting
	assert_eq!(approved["merges"][0]["proposal"], "succeeded");
	assert!(
		merge["decision"]["href"]
			.as_str()
			.is_some_and(|href| href.starts_with("/decisions#decision-"))
	);
	{
		let sonarr = stack.sonarr.state();
		// Both files imported as copies, the old entry gone, its files kept
		assert_eq!(sonarr.imported.len(), 2);
		assert!(
			sonarr
				.imported
				.iter()
				.all(|one| one["importMode"] == "copy")
		);
		assert_eq!(
			sonarr
				.series
				.iter()
				.map(|one| one["id"].clone())
				.collect::<Vec<_>>(),
			[json!(1)]
		);
		assert!(
			sonarr
				.episodes
				.iter()
				.filter(|one| one["seriesId"] == 1)
				.all(|one| one["hasFile"] == true)
		);
		assert_eq!(sonarr.left_on_disk.len(), 2);
	}
	assert!(
		stack
			.sonarr
			.writes()
			.iter()
			.all(|write| !write.query.contains("deleteFiles=true"))
	);
	stack.finish().await
}
