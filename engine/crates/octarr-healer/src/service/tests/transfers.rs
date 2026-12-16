//! The download clients through the whole service: invented transfers on two mock qBittorrents,
//! real files on disk hardlinked or copied as an arr imports them, read by the reconcile pass and
//! judged by the outcome pass, and every removal sent through the action kernel once the owner
//! approved it. Every name, hash and path is made up.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use octarr_core::actions::{APPROVE, Actor, Answer, DENY, Kernel, Mode, PlaybookMode, Via};
use octarr_core::events::Events;
use octarr_mocks::qbittorrent::{
	self as mock_qbittorrent, File, MockQBittorrent, QBittorrentState, Torrent,
};
use octarr_tentacles::qbittorrent::{self, QBittorrent};

use super::*;
use crate::playbooks::followup::settings::{LocalFolder, OutcomeSettings};
use crate::playbooks::followup::{OUTCOMES_JOB, SPACE_REMOVE, SWARM_SWAP};
use crate::settings::{PathMap, Settings};

const PACK: &str = "Lantern.Bay.S01.1080p.WEB";
const SINGLE: &str = "Lantern.Bay.S01E02.720p.WEB";
const GIB: i64 = 1 << 30;

fn episode_name(number: i64) -> String {
	format!("Lantern.Bay.S01E{number:02}.1080p.WEB.mkv")
}

/// Where the arr keeps episode `number`.
fn library_path(number: i64) -> String {
	format!("/tv/Lantern Bay/Season 01/Lantern Bay - S01E{number:02}.mkv")
}

fn write(path: &Path, bytes: usize) -> std::io::Result<()> {
	if let Some(parent) = path.parent() {
		std::fs::create_dir_all(parent)?;
	}
	std::fs::write(path, vec![7_u8; bytes])
}

fn now_seconds() -> i64 {
	i64::try_from(
		SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap_or_default()
			.as_secs(),
	)
	.unwrap_or_default()
}

/// A torrent of `files`, each `(name, size)`, saved under `/downloads` and finished ten days ago.
fn finished(hash: &str, name: &str, files: &[(String, i64)]) -> Torrent {
	let mut torrent = Torrent::new(hash, name, "uploading");
	torrent.completion_on = now_seconds() - 10 * 24 * 60 * 60;
	torrent.added_on = torrent.completion_on - 3600;
	"/downloads".clone_into(&mut torrent.save_path);
	torrent.files = files
		.iter()
		.map(|(name, size)| File {
			name: name.clone(),
			size: *size,
			progress: 1.0,
			priority: 1,
		})
		.collect();
	torrent.size = files.iter().map(|(_, size)| size).sum();
	torrent
}

/// A torrent still downloading, `seeds` connected, at `speed` bytes a second.
fn downloading(hash: &str, name: &str, size: i64, seeds: i64, speed: i64) -> Torrent {
	let mut torrent = Torrent::new(hash, name, "downloading");
	"/downloads".clone_into(&mut torrent.save_path);
	torrent.added_on = now_seconds() - 3600;
	torrent.size = size;
	torrent.downloaded = size / 100;
	torrent.progress = 0.01;
	torrent.num_seeds = seeds;
	torrent.dlspeed = speed;
	torrent.eta = 8_640_000;
	torrent.files = vec![File {
		name: format!("{name}/{name}.mkv"),
		size,
		progress: 0.01,
		priority: 1,
	}];
	torrent
}

/// A series of three episodes; those in `with_files` have their file in the library.
fn arr(with_files: &[i64], size: usize) -> SonarrState {
	let mut arr = SonarrState::new(KEY);
	let mut show = mock::series(1, "Lantern Bay");
	show["path"] = json!("/tv/Lantern Bay");
	arr.series = vec![show];
	for number in 1..=3 {
		let file = with_files.contains(&number).then_some(500 + number);
		arr.episodes
			.push(mock::episode(100 + number, 1, 1, number, file));
		if let Some(id) = file {
			arr.episode_files.push(arr_file(id, number, size));
		}
	}
	arr
}

fn arr_file(id: i64, number: i64, size: usize) -> Value {
	let mut file = mock::episode_file(id, 1, 1);
	file["path"] = json!(library_path(number));
	file["relativePath"] = json!(format!("Season 01/Lantern Bay - S01E{number:02}.mkv"));
	file["size"] = json!(size);
	file
}

/// A queue row of the arr for episode `episode`, downloading the torrent `hash`.
fn queued(id: i64, episode: i64, hash: &str) -> Value {
	let mut row = mock::queue_item(id, Some(1), Some(episode), "Lantern.Bay.S01E02");
	row["downloadId"] = json!(hash.to_ascii_uppercase());
	row
}

/// The healer with a kernel, a mock Sonarr and the mock qBittorrents `one` and `two`, over a
/// downloads folder and a library folder of the test's own.
struct Rig {
	dir: Scratch,
	db: Database,
	kernel: Kernel,
	jobs: Vec<Job>,
	router: Router,
	sonarr: MockSonarr,
	/// A second Sonarr, `sonarr-b`, when the test has one.
	second: Option<MockSonarr>,
	one: MockQBittorrent,
	two: MockQBittorrent,
	/// The job clock: each pass runs two hours after the last.
	clock: Arc<AtomicI64>,
}

/// How the rig's tentacles keep what they read, and what else it runs.
#[derive(Default)]
struct Extra {
	/// How long the arrs' queues and the clients' lists are kept; nothing is kept without it.
	kept: Option<(Duration, Duration)>,
	/// A second Sonarr's library.
	second: Option<SonarrState>,
	/// What the clients `one` and `two` are called, when not that.
	names: Option<(&'static str, &'static str)>,
}

impl Rig {
	async fn start(
		name: &str,
		sonarr: SonarrState,
		one: QBittorrentState,
		two: QBittorrentState,
		lay_out: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
	) -> Result<Self, Box<dyn std::error::Error>> {
		Self::start_with(name, (sonarr, one, two), Extra::default(), lay_out).await
	}

	async fn start_with(
		name: &str,
		(sonarr, one, two): (SonarrState, QBittorrentState, QBittorrentState),
		extra: Extra,
		lay_out: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
	) -> Result<Self, Box<dyn std::error::Error>> {
		let (queue_ttl, transfers_ttl) = extra.kept.unwrap_or((Duration::ZERO, Duration::ZERO));
		let dir = Scratch::new(name)?;
		lay_out(&dir.0.join("downloads"), &dir.0.join("tv"))?;
		let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
		let kernel = Kernel::new(db.clone(), Events::new(0));
		let mut registrar = Registrar::new().with_actions(kernel.clone());
		registrar.register(Healer::with_outcomes(
			Settings {
				download_paths: vec![PathMap {
					client: "/downloads".to_owned(),
					local: dir.0.join("downloads"),
				}],
				..Settings::default()
			},
			OutcomeSettings {
				library_paths: vec![LocalFolder {
					arr: "/tv".to_owned(),
					local: dir.0.join("tv"),
				}],
				..OutcomeSettings::default()
			},
		))?;
		db.migrate(&registrar.migrations()).await?;
		let (services, jobs) = registrar.mount(&Head {
			db: db.clone(),
			registry: Registry::new(),
			summaries: SummaryThreads::Caller,
		})?;
		let router = services.router();
		let sonarr = mock::start(sonarr).await?;
		let second = match extra.second {
			Some(state) => Some(mock::start(state).await?),
			None => None,
		};
		let one = mock_qbittorrent::start(one).await?;
		let two = mock_qbittorrent::start(two).await?;

		let connector = Connector::new()?;
		let client =
			|name: &str, url: &str| -> Result<Arc<QBittorrent>, Box<dyn std::error::Error>> {
				Ok(Arc::new(QBittorrent::new(
					&connector,
					name,
					QBittorrent::settings(url, Secret::new(KEY))?,
					qbittorrent::Options {
						transfers_ttl,
						..qbittorrent::Options::default()
					},
				)))
			};
		let arr = |name: &str, url: &str| -> Result<Arc<Sonarr>, Box<dyn std::error::Error>> {
			Ok(Arc::new(Sonarr::new(
				&connector,
				name,
				Sonarr::settings(url, Secret::new(KEY))?,
				Options {
					queue_ttl,
					library_ttl: Duration::ZERO,
					..Options::default()
				},
			)))
		};
		let (first, second_name) = extra.names.unwrap_or(("one", "two"));
		let mut clients = [(first, one.url()), (second_name, two.url())];
		// In the order of their names, as a configuration file lists them
		clients.sort();
		let mut apps = Apps::new().with("sonarr", arr("sonarr", &sonarr.url())?);
		for (name, url) in &clients {
			apps = apps.with(name, client(name, url)?);
		}
		if let Some(second) = second.as_ref() {
			apps = apps.with("sonarr-b", arr("sonarr-b", &second.url())?);
		}
		services.apply(&apps, &BTreeSet::new());

		Ok(Self {
			dir,
			db,
			kernel,
			jobs,
			router,
			sonarr,
			second,
			one,
			two,
			clock: Arc::new(AtomicI64::new(octarr_core::db::unix_ms())),
		})
	}

	fn library(&self) -> PathBuf {
		self.dir.0.join("tv")
	}

	fn downloads(&self) -> PathBuf {
		self.dir.0.join("downloads")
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

	/// The targets of the healer's proposals of `playbook`, with where each stands.
	async fn proposed(
		&self,
		playbook: &'static str,
	) -> Result<Vec<(String, String)>, Box<dyn std::error::Error>> {
		Ok(self
			.db
			.read(move |connection| {
				let mut statement = connection.prepare(
					"SELECT target, result FROM healer_outcome_proposals WHERE playbook = ?1
					ORDER BY target",
				)?;
				let rows = statement.query_map([playbook], |row| Ok((row.get(0)?, row.get(1)?)))?;
				Ok::<_, DbError>(rows.collect::<Result<Vec<_>, _>>()?)
			})
			.await?)
	}

	/// Answers the one open decision of `playbook` with `choice`, as the owner on the page.
	async fn answer(&self, playbook: &str, choice: &str) -> TestResult {
		self.answer_on(playbook, None, choice).await
	}

	/// Answers the open decision of `playbook`, about the transfer `hash` when one is given.
	async fn answer_on(&self, playbook: &str, hash: Option<&str>, choice: &str) -> TestResult {
		let open = self.kernel.decisions().await?.open;
		let decision = open
			.iter()
			.find(|decision| {
				decision.playbook == playbook
					&& hash.is_none_or(|hash| decision.target.id.eq_ignore_ascii_case(hash))
			})
			.ok_or_else(|| format!("no open decision of {playbook}"))?;
		self.kernel
			.answer(
				&decision.id,
				Answer {
					choice: choice.to_owned(),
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

/// The pack's three episodes imported into the library as hardlinks, and the single episode the
/// pack replaced, alone in the downloads.
fn pack_and_single(size: usize) -> impl FnOnce(&Path, &Path) -> std::io::Result<()> {
	move |downloads, library| {
		for number in 1..=3 {
			let source = downloads.join(PACK).join(episode_name(number));
			write(&source, size)?;
			let imported = library
				.join("Lantern Bay/Season 01")
				.join(format!("Lantern Bay - S01E{number:02}.mkv"));
			if let Some(parent) = imported.parent() {
				std::fs::create_dir_all(parent)?;
			}
			std::fs::hard_link(&source, &imported)?;
		}
		write(
			&downloads.join(SINGLE).join(format!("{SINGLE}.mkv")),
			size * 2,
		)
	}
}

fn pack_client(size: i64) -> (QBittorrentState, String, String) {
	let pack = mock_qbittorrent::hash(0xa1);
	let single = mock_qbittorrent::hash(0xb2);
	let mut client = QBittorrentState::new(KEY);
	client.add(finished(
		&pack,
		PACK,
		&(1..=3)
			.map(|number| (format!("{PACK}/{}", episode_name(number)), size))
			.collect::<Vec<_>>(),
	));
	client.add(finished(
		&single,
		SINGLE,
		&[(format!("{SINGLE}/{SINGLE}.mkv"), size * 2)],
	));
	(client, pack, single)
}

/// A superseded single episode on client `one`, proposed for removal and waiting for the owner.
async fn superseded(name: &str) -> Result<(Rig, String), Box<dyn std::error::Error>> {
	superseded_with(name, Extra::default()).await
}

async fn superseded_with(
	name: &str,
	extra: Extra,
) -> Result<(Rig, String), Box<dyn std::error::Error>> {
	let size = 4096;
	let (one, _, single) = pack_client(i64::try_from(size)?);
	let rig = Rig::start_with(
		name,
		(arr(&[1, 2, 3], size), one, QBittorrentState::new(KEY)),
		extra,
		pack_and_single(size),
	)
	.await?;
	rig.enable(&[SPACE_REMOVE]).await?;
	rig.pass().await?;
	Ok((rig, single))
}

#[tokio::test]
async fn the_same_hash_on_two_clients_is_judged_and_removed_on_its_own_client() -> TestResult {
	let hash = mock_qbittorrent::hash(0xc3);
	let mut one = QBittorrentState::new(KEY);
	one.add(finished(
		&hash,
		"Unrelated.Archive",
		&[("Unrelated.Archive/notes.txt".to_owned(), 100)],
	));
	let mut two = QBittorrentState::new(KEY);
	two.add(downloading(
		&hash,
		"Unrelated.Archive",
		4 * GIB,
		9,
		4_000_000,
	));
	let rig = Rig::start("same-hash", arr(&[], 1), one, two, |downloads, _| {
		write(&downloads.join("Unrelated.Archive/notes.txt"), 100)
	})
	.await?;
	rig.enable(&[SPACE_REMOVE]).await?;

	rig.pass().await?;
	let space = rig.get("/api/v1/healer/space").await?;
	let proposed = rig.proposed(SPACE_REMOVE).await?;
	rig.answer(SPACE_REMOVE, APPROVE).await?;
	let after = rig.get("/api/v1/healer/space").await?;

	let candidates = space["candidates"].as_array().ok_or("candidates")?;
	assert_eq!(candidates.len(), 1, "{space}");
	assert_eq!(candidates[0]["client"], "one");
	assert_eq!(candidates[0]["reason"], "orphan");
	assert_eq!(
		proposed,
		[(format!("one:{hash}"), "needs_decision".to_owned())]
	);
	// Only the finished copy on its own client went; the one still downloading stays
	assert_eq!(rig.one.state().removed, [(hash.clone(), true)]);
	assert_eq!(rig.two.state().removed.len(), 0);
	assert_eq!(after["candidates"][0]["proposal"], "succeeded");
	rig.finish().await
}

#[tokio::test]
async fn an_approved_removal_is_carried_out_and_the_page_shows_it_done() -> TestResult {
	let (rig, single) = superseded("space-approved").await?;
	let before = rig.get("/api/v1/healer/space").await?;

	rig.answer(SPACE_REMOVE, APPROVE).await?;
	let after = rig.get("/api/v1/healer/space").await?;

	assert_eq!(before["candidates"][0]["hash"], single);
	assert_eq!(before["candidates"][0]["proposal"], "needs_decision");
	assert_eq!(rig.one.state().removed, [(single, true)]);
	assert_eq!(after["candidates"][0]["proposal"], "succeeded");
	rig.finish().await
}

#[tokio::test]
async fn a_denied_removal_shows_denied_and_is_not_proposed_again() -> TestResult {
	let (rig, _) = superseded("space-denied").await?;

	rig.answer(SPACE_REMOVE, DENY).await?;
	let after = rig.get("/api/v1/healer/space").await?;
	rig.pass().await?;
	rig.pass().await?;
	rig.pass().await?;

	assert_eq!(after["candidates"][0]["proposal"], "denied");
	assert_eq!(rig.one.state().removed.len(), 0);
	assert_eq!(rig.kernel.decisions().await?.open.len(), 0);
	rig.finish().await
}

#[tokio::test]
async fn a_removal_is_refused_when_the_library_file_that_replaced_it_is_gone() -> TestResult {
	let (rig, _) = superseded("space-library-changed").await?;
	std::fs::remove_file(
		rig.library()
			.join("Lantern Bay/Season 01/Lantern Bay - S01E02.mkv"),
	)?;

	rig.answer(SPACE_REMOVE, APPROVE).await?;
	let after = rig.get("/api/v1/healer/space").await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert_ne!(after["candidates"][0]["proposal"], "succeeded");
	assert_ne!(after["candidates"][0]["proposal"], "needs_decision");
	rig.finish().await
}

#[tokio::test]
async fn a_removal_is_refused_when_an_arr_queues_the_transfer_again() -> TestResult {
	let (rig, single) = superseded("space-queued").await?;
	rig.sonarr.state().queue.push(queued(0xb2, 102, &single));

	rig.answer(SPACE_REMOVE, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	rig.finish().await
}

#[tokio::test]
async fn a_removal_the_healer_did_not_plan_is_refused() -> TestResult {
	let (rig, single) = superseded("space-unplanned").await?;
	// The report names the single on client one; an action for client two is no plan of it
	rig.db
		.write(|tx| {
			tx.execute("UPDATE healer_space SET client = 'two'", [])?;
			Ok::<_, DbError>(())
		})
		.await?;

	rig.answer(SPACE_REMOVE, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert!(rig.one.state().torrent(&single).is_some());
	rig.finish().await
}

/// A slow transfer for the second episode on client `one`, and a faster one of the same episode
/// the arr grabbed too, on client `two`; both in the arr's queue. Watched over two passes.
async fn slow_and_fast(name: &str) -> Result<(Rig, String, String), Box<dyn std::error::Error>> {
	slow_and_fast_with(name, Extra::default()).await
}

async fn slow_and_fast_with(
	name: &str,
	extra: Extra,
) -> Result<(Rig, String, String), Box<dyn std::error::Error>> {
	let slow = mock_qbittorrent::hash(0xd4);
	let fast = mock_qbittorrent::hash(0xe5);
	let mut one = QBittorrentState::new(KEY);
	one.add(downloading(
		&slow,
		"Lantern.Bay.S01E02.2160p",
		10 * GIB,
		1,
		1000,
	));
	let mut two = QBittorrentState::new(KEY);
	two.add(downloading(
		&fast,
		"Lantern.Bay.S01E02.1080p",
		4 * GIB,
		40,
		4_000_000,
	));
	let mut sonarr = arr(&[1, 3], 1);
	sonarr.queue = vec![queued(0xd4, 102, &slow), queued(0xe5, 102, &fast)];
	let rig = Rig::start_with(name, (sonarr, one, two), extra, |_, _| Ok(())).await?;
	rig.enable(&[SWARM_SWAP]).await?;

	rig.pass().await?;
	// Two hours on, the slow one gained 7.2 MB: a thousand bytes a second from its one seed
	if let Some(torrent) = rig.one.state().torrent(&slow) {
		torrent.downloaded += 7_200_000;
	}
	rig.pass().await?;
	Ok((rig, slow, fast))
}

#[tokio::test]
async fn a_slow_transfer_with_a_faster_one_of_the_same_episode_is_offered_as_a_swap() -> TestResult
{
	let (rig, slow, fast) = slow_and_fast("swap-offered").await?;

	let proposed = rig.proposed(SWARM_SWAP).await?;
	let open = rig.kernel.decisions().await?.open;
	rig.answer(SWARM_SWAP, APPROVE).await?;

	assert_eq!(
		proposed,
		[(format!("one:{slow}"), "needs_decision".to_owned())]
	);
	assert!(open.iter().any(|decision| decision.playbook == SWARM_SWAP));
	// The replacement is on its client and receiving data: the slow one goes, and only it
	assert_eq!(rig.one.state().removed, [(slow, true)]);
	assert_eq!(rig.two.state().removed.len(), 0);
	assert!(rig.two.state().torrent(&fast).is_some());
	rig.finish().await
}

#[tokio::test]
async fn a_swap_keeps_the_slow_transfer_while_its_replacement_has_not_landed() -> TestResult {
	let (rig, slow, fast) = slow_and_fast("swap-not-landed").await?;
	rig.two
		.state()
		.torrents
		.retain(|torrent| !torrent.hash.eq_ignore_ascii_case(&fast));

	rig.answer(SWARM_SWAP, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert!(rig.one.state().torrent(&slow).is_some());
	rig.finish().await
}

#[tokio::test]
async fn an_import_copied_out_of_a_kept_torrent_is_reported_as_a_copy() -> TestResult {
	let size = 4096_usize;
	let single = mock_qbittorrent::hash(0xb2);
	let mut one = QBittorrentState::new(KEY);
	one.add(finished(
		&single,
		SINGLE,
		&[(format!("{SINGLE}/{SINGLE}.mkv"), i64::try_from(size)?)],
	));
	let mut sonarr = arr(&[1, 3], size);
	sonarr.queue = vec![queued(0xb2, 102, &single)];
	let rig = Rig::start(
		"copied",
		sonarr,
		one,
		QBittorrentState::new(KEY),
		move |downloads, library| {
			write(&downloads.join(SINGLE).join(format!("{SINGLE}.mkv")), size)?;
			for number in [1, 3] {
				write(
					&library
						.join("Lantern Bay/Season 01")
						.join(format!("Lantern Bay - S01E{number:02}.mkv")),
					size,
				)?;
			}
			Ok(())
		},
	)
	.await?;

	// The arr's queue names the torrent for the second episode, then the arr imports it as a copy
	rig.pass().await?;
	std::fs::copy(
		rig.downloads().join(SINGLE).join(format!("{SINGLE}.mkv")),
		rig.library()
			.join("Lantern Bay/Season 01/Lantern Bay - S01E02.mkv"),
	)?;
	{
		let mut sonarr = rig.sonarr.state();
		sonarr.queue.clear();
		if let Some(episode) = sonarr.episodes.iter_mut().find(|one| one["id"] == 102) {
			episode["hasFile"] = json!(true);
			episode["episodeFileId"] = json!(502);
		}
		sonarr.episode_files.push(arr_file(502, 2, size));
	}
	rig.pass().await?;
	let space = rig.get("/api/v1/healer/space").await?;
	let verdicts = rig
		.db
		.read(|connection| {
			let mut statement =
				connection.prepare("SELECT client, hash, verdict FROM healer_transfer_verdicts")?;
			let rows = statement.query_map([], |row| {
				Ok((
					row.get::<_, String>(0)?,
					row.get::<_, String>(1)?,
					row.get::<_, String>(2)?,
				))
			})?;
			Ok::<_, DbError>(rows.collect::<Result<Vec<_>, _>>()?)
		})
		.await?;

	assert_eq!(space["copies"], 1, "{space}");
	assert_eq!(
		verdicts,
		[("one".to_owned(), single.clone(), "copied".to_owned())]
	);
	// The copy is still the library's source: never a candidate for removal
	assert_eq!(space["candidates"], json!([]));
	rig.finish().await
}

/// Keeps the arrs' queues for five seconds and the clients' lists for two, as a busy install
/// would: longer than any test takes.
fn kept() -> Extra {
	Extra {
		kept: Some((Duration::from_secs(5), Duration::from_secs(2))),
		second: None,
		names: None,
	}
}

#[tokio::test]
async fn a_queue_kept_from_before_the_approval_does_not_let_a_queued_transfer_go() -> TestResult {
	let (rig, single) = superseded_with("space-queued-kept", kept()).await?;
	rig.sonarr.state().queue.push(queued(0xb2, 102, &single));

	rig.answer(SPACE_REMOVE, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	rig.finish().await
}

#[tokio::test]
async fn a_removal_is_refused_while_another_client_does_not_answer() -> TestResult {
	let (rig, _) = superseded("space-client-down").await?;
	rig.two.inject("*", octarr_mocks::Fault::ServerError(500));

	rig.answer(SPACE_REMOVE, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	rig.finish().await
}

#[tokio::test]
async fn a_removal_approved_for_one_reason_is_refused_once_it_is_unneeded_for_another() -> TestResult
{
	let (rig, single) = superseded("space-reason-changed").await?;
	// The arr drops the series: the single is no longer replaced by the pack, it serves nothing
	{
		let mut sonarr = rig.sonarr.state();
		sonarr.series.clear();
		sonarr.episodes.clear();
		sonarr.episode_files.clear();
	}
	rig.pass().await?;
	let space = rig.get("/api/v1/healer/space").await?;

	rig.answer_on(SPACE_REMOVE, Some(&single), APPROVE).await?;

	let row = space["candidates"]
		.as_array()
		.and_then(|rows| rows.iter().find(|row| row["hash"] == single))
		.ok_or_else(|| format!("no row of the single in {space}"))?;
	assert_eq!(row["reason"], "orphan");
	assert_eq!(rig.one.state().removed.len(), 0);
	rig.finish().await
}

#[tokio::test]
async fn a_list_kept_from_before_the_approval_does_not_stand_in_for_a_replacement() -> TestResult {
	let (rig, slow, fast) = slow_and_fast_with("swap-kept", kept()).await?;
	rig.two
		.state()
		.torrents
		.retain(|torrent| !torrent.hash.eq_ignore_ascii_case(&fast));

	rig.answer(SWARM_SWAP, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert!(rig.one.state().torrent(&slow).is_some());
	rig.finish().await
}

/// A slow transfer and a fast one, the arrs' queues linking them as `queue` gives, watched over
/// two passes.
async fn swap_between(
	name: &str,
	queue: impl FnOnce(&str, &str) -> (Vec<Value>, Vec<Value>),
) -> Result<Rig, Box<dyn std::error::Error>> {
	let slow = mock_qbittorrent::hash(0xd4);
	let fast = mock_qbittorrent::hash(0xe5);
	let mut one = QBittorrentState::new(KEY);
	one.add(downloading(
		&slow,
		"Lantern.Bay.S01E02-E03.2160p",
		10 * GIB,
		1,
		1000,
	));
	let mut two = QBittorrentState::new(KEY);
	two.add(downloading(
		&fast,
		"Lantern.Bay.S01E02.1080p",
		4 * GIB,
		40,
		4_000_000,
	));
	let (first, second) = queue(&slow, &fast);
	let mut sonarr = arr(&[1], 1);
	sonarr.queue = first;
	let mut other = arr(&[1], 1);
	other.queue = second;
	let rig = Rig::start_with(
		name,
		(sonarr, one, two),
		Extra {
			kept: None,
			second: Some(other),
			names: None,
		},
		|_, _| Ok(()),
	)
	.await?;
	rig.enable(&[SWARM_SWAP]).await?;

	rig.pass().await?;
	if let Some(torrent) = rig.one.state().torrent(&slow) {
		torrent.downloaded += 7_200_000;
	}
	rig.pass().await?;
	Ok(rig)
}

#[tokio::test]
async fn a_replacement_for_one_episode_of_a_slow_two_episode_transfer_is_no_swap() -> TestResult {
	let rig = swap_between("swap-partial", |slow, fast| {
		(
			vec![
				queued(0xd4, 102, slow),
				queued(0xd5, 103, slow),
				queued(0xe5, 102, fast),
			],
			Vec::new(),
		)
	})
	.await?;

	assert_eq!(rig.proposed(SWARM_SWAP).await?, []);
	assert_eq!(rig.kernel.decisions().await?.open.len(), 0);
	rig.finish().await
}

#[tokio::test]
async fn the_same_episode_number_in_another_arr_is_no_replacement() -> TestResult {
	let rig = swap_between("swap-other-arr", |slow, fast| {
		(vec![queued(0xd4, 102, slow)], vec![queued(0xe5, 102, fast)])
	})
	.await?;

	assert_eq!(rig.proposed(SWARM_SWAP).await?, []);
	assert!(rig.second.is_some());
	rig.finish().await
}

/// How the other release the arr's queue named sits next to `single`.
#[derive(Clone, Copy)]
enum Rival {
	/// A bigger file on client `one`, named before `single` when `true`.
	Bigger { first: bool },
	/// A file of the same size and episode on client `two`.
	TwinOnTwo,
	/// A file of the same size and episode on client `two`, which stops giving `route` once the
	/// queue is read.
	TwinOnTwoUnread { route: &'static str },
}

/// The second episode imported as a copy out of the torrent `single`, kept on client `one`, while
/// the arr's queue named `single` and the `rival` release.
async fn copied_while_two_were_queued(
	name: &str,
	rival: Rival,
) -> Result<(Value, Vec<(String, String, String)>), Box<dyn std::error::Error>> {
	let size = 4096_usize;
	let single = mock_qbittorrent::hash(0xb2);
	let other = mock_qbittorrent::hash(0xb3);
	let mut one = QBittorrentState::new(KEY);
	let mut two = QBittorrentState::new(KEY);
	one.add(finished(
		&single,
		SINGLE,
		&[(format!("{SINGLE}/{SINGLE}.mkv"), i64::try_from(size)?)],
	));
	let (holder, rival_size, single_first) = match rival {
		Rival::Bigger { first } => (&mut one, size * 3, !first),
		Rival::TwinOnTwo | Rival::TwinOnTwoUnread { .. } => (&mut two, size, true),
	};
	holder.add(finished(
		&other,
		"Lantern.Bay.S01E02.2160p.WEB",
		&[(
			"Lantern.Bay.S01E02.2160p.WEB/Lantern.Bay.S01E02.2160p.WEB.mkv".to_owned(),
			i64::try_from(rival_size)?,
		)],
	));
	let mut sonarr = arr(&[1, 3], size);
	let (a, b) = (queued(0xb2, 102, &single), queued(0xb3, 102, &other));
	sonarr.queue = if single_first { vec![a, b] } else { vec![b, a] };
	let rig = Rig::start(name, sonarr, one, two, move |downloads, library| {
		write(&downloads.join(SINGLE).join(format!("{SINGLE}.mkv")), size)?;
		for number in [1, 3] {
			write(
				&library
					.join("Lantern Bay/Season 01")
					.join(format!("Lantern Bay - S01E{number:02}.mkv")),
				size,
			)?;
		}
		Ok(())
	})
	.await?;

	rig.pass().await?;
	if let Rival::TwinOnTwoUnread { route } = rival {
		rig.two.inject(route, octarr_mocks::Fault::ServerError(500));
	}
	std::fs::copy(
		rig.downloads().join(SINGLE).join(format!("{SINGLE}.mkv")),
		rig.library()
			.join("Lantern Bay/Season 01/Lantern Bay - S01E02.mkv"),
	)?;
	{
		let mut sonarr = rig.sonarr.state();
		sonarr.queue.clear();
		if let Some(episode) = sonarr.episodes.iter_mut().find(|one| one["id"] == 102) {
			episode["hasFile"] = json!(true);
			episode["episodeFileId"] = json!(502);
		}
		sonarr.episode_files.push(arr_file(502, 2, size));
	}
	rig.pass().await?;
	let space = rig.get("/api/v1/healer/space").await?;
	let verdicts = rig
		.db
		.read(|connection| {
			let mut statement = connection.prepare(
				"SELECT client, hash, verdict FROM healer_transfer_verdicts
				WHERE verdict = 'copied' ORDER BY hash",
			)?;
			let rows =
				statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
			Ok::<_, DbError>(rows.collect::<Result<Vec<_>, _>>()?)
		})
		.await?;
	rig.finish().await?;
	Ok((space, verdicts))
}

#[tokio::test]
async fn a_copy_is_traced_to_its_torrent_whichever_order_the_queue_named_two_in() -> TestResult {
	let single = mock_qbittorrent::hash(0xb2);

	let (space_ab, copied_ab) =
		copied_while_two_were_queued("copied-ab", Rival::Bigger { first: false }).await?;
	let (space_ba, copied_ba) =
		copied_while_two_were_queued("copied-ba", Rival::Bigger { first: true }).await?;

	let expected = [("one".to_owned(), single, "copied".to_owned())];
	assert_eq!(space_ab["copies"], 1, "{space_ab}");
	assert_eq!(space_ba["copies"], 1, "{space_ba}");
	assert_eq!(copied_ab, expected);
	assert_eq!(copied_ba, expected);
	Ok(())
}

#[tokio::test]
async fn a_copy_two_clients_could_each_have_given_is_credited_to_neither() -> TestResult {
	let (space, copied) = copied_while_two_were_queued("copied-twins", Rival::TwinOnTwo).await?;

	assert_eq!(space["copies"], 0, "{space}");
	assert_eq!(copied, []);
	Ok(())
}

#[tokio::test]
async fn a_swap_is_refused_once_the_slow_transfer_holds_an_episode_the_replacement_does_not()
-> TestResult {
	let (rig, slow, _) = slow_and_fast("swap-grown").await?;
	rig.sonarr.state().queue.push(queued(0xd5, 103, &slow));

	rig.answer(SWARM_SWAP, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert!(rig.one.state().torrent(&slow).is_some());
	rig.finish().await
}

#[tokio::test]
async fn a_swap_is_refused_once_the_arr_no_longer_queues_the_replacement() -> TestResult {
	let (rig, slow, fast) = slow_and_fast("swap-dropped").await?;
	rig.sonarr.state().queue.retain(|row| {
		row["downloadId"]
			.as_str()
			.is_none_or(|id| !id.eq_ignore_ascii_case(&fast))
	});

	rig.answer(SWARM_SWAP, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert!(rig.one.state().torrent(&slow).is_some());
	rig.finish().await
}

#[tokio::test]
async fn a_copy_is_credited_to_no_one_while_a_client_holding_another_grab_does_not_answer()
-> TestResult {
	let (space, copied) =
		copied_while_two_were_queued("copied-unanswered", Rival::TwinOnTwoUnread { route: "*" })
			.await?;

	assert_eq!(space["copies"], 0, "{space}");
	assert_eq!(copied, []);
	Ok(())
}

#[tokio::test]
async fn a_copy_is_credited_to_no_one_while_another_grab_s_files_could_not_be_read() -> TestResult {
	let (space, copied) = copied_while_two_were_queued(
		"copied-unread",
		Rival::TwinOnTwoUnread {
			route: "/api/v2/torrents/files",
		},
	)
	.await?;

	assert_eq!(space["copies"], 0, "{space}");
	assert_eq!(copied, []);
	Ok(())
}

#[tokio::test]
async fn a_swap_is_refused_once_the_arr_names_another_client_for_the_replacement() -> TestResult {
	let (rig, slow, fast) = slow_and_fast("swap-moved").await?;
	if let Some(row) = rig.sonarr.state().queue.iter_mut().find(|row| {
		row["downloadId"]
			.as_str()
			.is_some_and(|id| id.eq_ignore_ascii_case(&fast))
	}) {
		row["downloadClient"] = json!("one");
	}

	rig.answer(SWARM_SWAP, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert!(rig.one.state().torrent(&slow).is_some());
	rig.finish().await
}

/// A swap offered between the slow transfer on a client called `slow` and the fast one on a
/// client called `fast`, then the arr's queue row of the fast one naming the client `written`.
async fn swap_named(
	name: &str,
	(slow, fast): (&'static str, &'static str),
	written: &str,
) -> Result<(Rig, String), Box<dyn std::error::Error>> {
	let (rig, slow_hash, fast_hash) = slow_and_fast_with(
		name,
		Extra {
			names: Some((slow, fast)),
			..Extra::default()
		},
	)
	.await?;
	if let Some(row) = rig.sonarr.state().queue.iter_mut().find(|row| {
		row["downloadId"]
			.as_str()
			.is_some_and(|id| id.eq_ignore_ascii_case(&fast_hash))
	}) {
		row["downloadClient"] = json!(written);
	}
	Ok((rig, slow_hash))
}

#[tokio::test]
async fn a_queue_row_naming_a_client_exactly_belongs_to_that_client_only() -> TestResult {
	let (rig, slow) = swap_named("swap-exact", ("dla", "dl-a"), "dla").await?;

	rig.answer(SWARM_SWAP, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert!(rig.one.state().torrent(&slow).is_some());
	rig.finish().await
}

#[tokio::test]
async fn a_queue_row_whose_client_name_fits_two_clients_belongs_to_neither() -> TestResult {
	let (rig, slow) = swap_named("swap-alike", ("dl_a", "dl-a"), "dla").await?;

	rig.answer(SWARM_SWAP, APPROVE).await?;

	assert_eq!(rig.one.state().removed.len(), 0);
	assert!(rig.one.state().torrent(&slow).is_some());
	rig.finish().await
}
