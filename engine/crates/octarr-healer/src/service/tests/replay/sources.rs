//! Replays of sources that fail, come back partial, restart, or answer slowly, and of the
//! sources a full pass reads besides the libraries. Every name, path, id and secret is made up.

use octarr_core::db::DbError;
use octarr_mocks::prowlarr as mock_prowlarr_values;
use octarr_tentacles::health::{Tentacle as _, TentacleId};
use octarr_tentacles::http::Traffic;

use super::*;
use crate::service::reconcile::QUEUE_REQUESTS_PER_MINUTE;

/// Five minutes: a full read is due again after them.
const FULL: i64 = 5 * 60_000;

/// Every item of `app` with its clocks, in key order.
async fn item_clocks(
	replay: &Replay,
	app: &'static str,
) -> Result<Vec<(String, i64, i64)>, Box<dyn std::error::Error>> {
	Ok(replay
		.db
		.read(move |connection| {
			let mut statement = connection.prepare(
				"SELECT key, first_seen_at, last_observed_at FROM healer_items WHERE app = ?1
				ORDER BY key",
			)?;
			let found =
				statement.query_map([app], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
			Ok::<_, DbError>(found.collect::<Result<Vec<_>, _>>()?)
		})
		.await?)
}

/// The first column of every row `sql` selects, as text.
async fn texts(
	replay: &Replay,
	sql: &'static str,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
	Ok(replay
		.db
		.read(move |connection| {
			let mut statement = connection.prepare(sql)?;
			let found = statement.query_map([], |row| row.get::<_, String>(0))?;
			Ok::<_, DbError>(found.collect::<Result<Vec<_>, _>>()?)
		})
		.await?)
}

fn app<'a>(overview: &'a Value, name: &str) -> Result<&'a Value, Box<dyn std::error::Error>> {
	Ok(overview["apps"]
		.as_array()
		.into_iter()
		.flatten()
		.find(|app| app["name"] == name)
		.ok_or_else(|| format!("no {name} row"))?)
}

/// The grid as read: every season of every series with its counts, less the overdue count the
/// diagnosis gives it.
fn held(library: &Value) -> Value {
	let mut series = library["series"].clone();
	for one in series.as_array_mut().into_iter().flatten() {
		for season in one["seasons"].as_array_mut().into_iter().flatten() {
			if let Some(season) = season.as_object_mut() {
				season.remove("overdue");
				season.remove("status");
			}
		}
	}
	series
}

fn open_keys(overview: &Value) -> BTreeSet<String> {
	overview["incidents"]
		.as_array()
		.into_iter()
		.flatten()
		.filter_map(|incident| incident["key"].as_str().map(str::to_owned))
		.collect()
}

/// A gapped library with three rows joined to three downloading torrents.
fn library_with_downloads() -> Result<Setup, Box<dyn std::error::Error>> {
	let (mut state, _, _) = gapped_library();
	let mut client = QBittorrentState::new(KEY);
	for n in 1..=3_i64 {
		let episode = 10_000 + 100 + n;
		state.queue.push(row(n, Some(1), Some(episode), Some(1)));
		let mut torrent = Torrent::new(
			&hash(u32::try_from(n)?),
			&format!("Invented.Release.{n}"),
			"downloading",
		);
		torrent.progress = 0.5;
		client.torrents.push(torrent);
	}
	let mut setup = Setup::new(state);
	setup.qbittorrent = client;
	Ok(setup)
}

#[tokio::test]
async fn a_source_that_stops_answering_keeps_its_last_complete_read() -> TestResult {
	let replay = Replay::start("stale", library_with_downloads()?).await?;
	replay.pass().await?;
	let items = item_clocks(&replay, "sonarr").await?;
	let library = replay.get("/api/v1/healer/library").await?;
	let queue = replay.get("/api/v1/healer/queue").await?;
	let transfers = texts(&replay, "SELECT id FROM healer_transfers ORDER BY id").await?;

	replay.sonarr.inject("*", Fault::ServerError(500));
	replay.qbittorrent.inject("*", Fault::ServerError(500));
	replay.wait(FULL);
	replay.pass().await?;
	replay.pass().await?;

	let overview = replay.overview().await?;
	assert_eq!(overview["lastPass"]["complete"], false);
	assert!(count(&overview, "staleSources") >= 2);
	let sonarr = app(&overview, "sonarr")?;
	assert!(sonarr["libraryStaleSince"].is_i64());
	assert!(sonarr["queueStaleSince"].is_i64());
	assert!(app(&overview, "qbittorrent")?["queueStaleSince"].is_i64());
	// Every item, row and transfer stands as the last complete read left it, clocks and all
	assert_eq!(item_clocks(&replay, "sonarr").await?, items);
	let stale_library = replay.get("/api/v1/healer/library").await?;
	// What the read held stands; only what the diagnosis makes of it may move, now that the app
	// is down
	assert_eq!(held(&stale_library), held(&library));
	assert_eq!(
		stale_library["totals"]["missing"],
		library["totals"]["missing"]
	);
	assert_eq!(stale_library["totals"]["libraryStale"], true);
	let stale_queue = replay.get("/api/v1/healer/queue").await?;
	assert_eq!(stale_queue["rows"], queue["rows"]);
	assert!(stale_queue["staleSince"].is_i64());
	assert_eq!(
		texts(&replay, "SELECT id FROM healer_transfers ORDER BY id").await?,
		transfers
	);

	// A complete read that shows a series gone is believed
	replay.sonarr.clear_faults();
	replay.qbittorrent.clear_faults();
	{
		let mut state = replay.sonarr.state();
		state.series.retain(|series| series["id"] != 9);
		state.episodes.retain(|episode| episode["seriesId"] != 9);
		state.episode_files.retain(|file| file["seriesId"] != 9);
	}
	replay.wait(FULL);
	replay.pass().await?;

	let overview = replay.overview().await?;
	assert_eq!(overview["lastPass"]["complete"], true);
	assert_eq!(app(&overview, "sonarr")?["libraryStaleSince"], Value::Null);
	let fresh = replay.get("/api/v1/healer/library").await?;
	assert_eq!(fresh["series"].as_array().map(Vec::len), Some(8));
	assert!(item_clocks(&replay, "sonarr").await?.len() < items.len());
	replay.finish().await
}

#[tokio::test]
async fn a_partial_library_read_shrinks_nothing() -> TestResult {
	let (state, _, _) = gapped_library();
	let replay = Replay::start("partial", Setup::new(state)).await?;
	replay.pass().await?;
	let items = item_clocks(&replay, "sonarr").await?;
	let seasons = texts(
		&replay,
		"SELECT app || ':' || series_id || ':' || number || ':' || missing FROM healer_seasons
		ORDER BY 1",
	)
	.await?;

	// One series' episodes fail: the read is partial
	replay
		.sonarr
		.inject_times("/api/v3/episode", Fault::ServerError(500), 1);
	replay.wait(FULL);
	replay.pass().await?;

	let overview = replay.overview().await?;
	assert_eq!(overview["lastPass"]["complete"], false);
	assert!(app(&overview, "sonarr")?["libraryStaleSince"].is_i64());
	assert_eq!(item_clocks(&replay, "sonarr").await?, items);
	assert_eq!(
		texts(
			&replay,
			"SELECT app || ':' || series_id || ':' || number || ':' || missing FROM healer_seasons
			ORDER BY 1",
		)
		.await?,
		seasons
	);
	replay.finish().await
}

/// After a restart nothing complete of the queue or the client is in memory: when their first
/// read fails and the next pass does not ask again, inside the request budget, the stored rows
/// and their clocks stay as the last complete read left them.
#[tokio::test]
async fn a_failed_read_after_a_restart_that_a_pass_reuses_keeps_the_stored_rows() -> TestResult {
	let replay = Replay::start("reused", library_with_downloads()?).await?;
	replay.pass().await?;
	let queue_sql = "SELECT app || ':' || id || ':' || last_observed_at || ':' || first_seen_at
		FROM healer_queue ORDER BY app, id";
	let transfer_sql =
		"SELECT client || ':' || id || ':' || last_observed_at || ':' || first_seen_at
		FROM healer_transfers ORDER BY client, id";
	let rows = texts(&replay, queue_sql).await?;
	let transfers = texts(&replay, transfer_sql).await?;
	assert_eq!(rows.len(), 3);
	assert_eq!(transfers.len(), 3);

	let replay = replay.restart().await?;
	replay
		.sonarr
		.inject("/api/v3/queue", Fault::ServerError(500));
	replay
		.qbittorrent
		.inject("/api/v2/sync/maindata", Fault::ServerError(500));
	// The first read fails; six seconds on, the next pass is inside the budget and asks nothing
	replay.pass_then(6_000).await?;
	let asked = replay.sonarr.requests_to("/api/v3/queue").len();
	replay.pass().await?;
	assert_eq!(replay.sonarr.requests_to("/api/v3/queue").len(), asked);

	assert_eq!(texts(&replay, queue_sql).await?, rows);
	assert_eq!(texts(&replay, transfer_sql).await?, transfers);
	let queue = replay.get("/api/v1/healer/queue").await?;
	assert_eq!(queue["rows"].as_array().map(Vec::len), Some(3));
	assert!(queue["staleSince"].is_i64(), "{queue}");
	let overview = replay.overview().await?;
	assert!(app(&overview, "sonarr")?["queueStaleSince"].is_i64());
	assert!(app(&overview, "qbittorrent")?["queueStaleSince"].is_i64());
	replay.finish().await
}

/// A status list that does not come is no news that every indexer is well: the last statuses
/// stand in, stale, and an indexer's incident waits for a status read afresh to resolve.
#[tokio::test]
async fn an_indexer_status_that_could_not_be_read_resolves_nothing() -> TestResult {
	let (state, _, _) = gapped_library();
	let mut setup = Setup::new(state);
	// Indexer 2 is backed off for years
	setup.prowlarr = ProwlarrState::example(KEY);
	let replay = Replay::start("statuses", setup).await?;
	replay.pass().await?;
	let indexer = |overview: &Value| {
		open_keys(overview)
			.into_iter()
			.filter(|key| key.contains("indexer"))
			.collect::<Vec<_>>()
	};
	let open = indexer(&replay.overview().await?);
	assert_eq!(open.len(), 1, "{open:?}");

	replay
		.prowlarr
		.inject("/api/v1/indexerstatus", Fault::ServerError(500));
	replay.wait(FULL);
	replay.pass().await?;
	// However many passes it takes
	for _ in 0..5 {
		replay.pass().await?;
	}
	let overview = replay.overview().await?;
	assert_eq!(indexer(&overview), open);
	assert!(count(&overview, "staleSources") >= 1);
	assert_eq!(overview["lastPass"]["complete"], false);
	let state = texts(
		&replay,
		"SELECT state FROM healer_incidents WHERE key LIKE '%indexer%'",
	)
	.await?;
	assert!(!state.iter().any(|state| state == "resolved"), "{state:?}");

	// The statuses come again, and the indexer is well: now it resolves
	replay.prowlarr.clear_faults();
	replay.prowlarr.state().indexer_statuses.clear();
	replay.wait(FULL);
	replay.pass().await?;
	assert_eq!(indexer(&replay.overview().await?), Vec::<String>::new());
	replay.finish().await
}

/// An incident a later full pass no longer finds is resolved in its row alone, its body left as
/// the last pass that held it wrote it: what the incident says of itself is read from the row.
#[tokio::test]
async fn an_incident_a_later_pass_no_longer_finds_says_it_resolved() -> TestResult {
	let (state, _, _) = gapped_library();
	let replay = Replay::start("resolved-prose", Setup::new(state)).await?;
	replay.pass().await?;
	let key = "season:1:1:F-S1";
	assert!(open_keys(&replay.overview().await?).contains(key));
	let path = format!("/api/v1/healer/incidents/{key}");
	let seen = replay.get(&path).await?;

	// Every episode of the season gets its file
	{
		let mut sonarr = replay.sonarr.state();
		let mut files = Vec::new();
		for episode in &mut sonarr.episodes {
			if episode["seriesId"] == 1
				&& episode["seasonNumber"] == 1
				&& episode["hasFile"] != true
			{
				let id = episode["id"].as_i64().unwrap_or_default();
				episode["hasFile"] = json!(true);
				episode["episodeFileId"] = json!(id);
				files.push(mock::episode_file(id, 1, 1));
			}
		}
		sonarr.episode_files.extend(files);
	}
	replay.wait(FULL);
	replay.pass().await?;
	let resolved = replay.get(&path).await?;

	let text = |detail: &Value| {
		detail["explanation"]
			.as_str()
			.unwrap_or_default()
			.to_owned()
	};
	assert!(text(&seen).contains("It was last seen at"), "{seen}");
	assert_eq!(resolved["summary"]["state"], "resolved", "{resolved}");
	assert!(resolved["summary"]["resolvedAt"].is_i64(), "{resolved}");
	assert!(text(&resolved).contains("It resolved at"), "{resolved}");
	assert!(!text(&resolved).contains("last seen"), "{resolved}");
	replay.finish().await
}

#[tokio::test]
async fn a_restart_s_degraded_first_pass_resolves_nothing_it_could_not_see() -> TestResult {
	let (state, _, _) = gapped_library();
	let replay = Replay::start("restart", Setup::new(state)).await?;
	replay.pass().await?;
	let open = open_keys(&replay.overview().await?);
	let file_since = texts(
		&replay,
		"SELECT key || ':' || file_since FROM healer_items WHERE file_since IS NOT NULL
		ORDER BY key",
	)
	.await?;
	assert!(!open.is_empty());
	assert_ne!(file_since, Vec::<String>::new());

	let replay = replay.restart().await?;
	replay.sonarr.inject("*", Fault::ServerError(503));
	replay.pass().await?;

	let degraded = replay.overview().await?;
	assert_eq!(degraded["lastPass"]["complete"], false);
	let still_open = open_keys(&degraded);
	assert!(
		open.is_subset(&still_open),
		"{open:?} against {still_open:?}"
	);
	assert_eq!(incidents_of(&degraded, "F-C6"), 1);
	assert_eq!(
		texts(
			&replay,
			"SELECT key FROM healer_incidents WHERE resolved_at IS NOT NULL",
		)
		.await?,
		Vec::<String>::new()
	);

	// The app answers again: its own incident closes, the items' stay as they are
	replay.sonarr.clear_faults();
	replay.wait(FULL);
	replay.pass().await?;

	let recovered = replay.overview().await?;
	assert_eq!(recovered["lastPass"]["complete"], true);
	assert_eq!(incidents_of(&recovered, "F-C6"), 0);
	assert_eq!(open_keys(&recovered), open);
	assert_eq!(
		texts(
			&replay,
			"SELECT key || ':' || file_since FROM healer_items WHERE file_since IS NOT NULL
			ORDER BY key",
		)
		.await?,
		file_since
	);
	replay.finish().await
}

#[tokio::test]
async fn no_secret_is_kept_in_a_snapshot_or_answered() -> TestResult {
	let sentinel = "sentinel-secret-never-stored-4b7d";
	let (mut state, _, _) = gapped_library();
	state.media_management["apiKey"] = json!(sentinel);
	state.root_folders = vec![json!({
		"id": 1,
		"path": "/srv/invented/shows",
		"accessible": true,
		"freeSpace": 1,
		"password": sentinel,
	})];
	let mut setup = Setup::new(state);
	let mut indexer = mock_prowlarr_values::indexer(1, "Invented Indexer");
	indexer["fields"] = json!([
		{ "name": "apiKey", "value": sentinel },
		{ "name": "baseUrl", "value": "https://indexer.invalid" },
	]);
	setup.prowlarr.indexers = vec![indexer];
	let replay = Replay::start("secrets", setup).await?;

	replay.pass().await?;

	let snapshots = texts(
		&replay,
		"SELECT app || ' ' || name || ' ' || body FROM healer_settings_snapshots ORDER BY 1",
	)
	.await?;
	let names: BTreeSet<String> = snapshots
		.iter()
		.filter_map(|row| {
			let mut parts = row.splitn(3, ' ');
			Some(format!("{} {}", parts.next()?, parts.next()?))
		})
		.collect();
	for name in [
		"sonarr media_management",
		"sonarr root_folders",
		"sonarr tags",
		"radarr root_folders",
		"prowlarr indexers",
	] {
		assert!(names.contains(name), "{name} in {names:?}");
	}
	for body in &snapshots {
		assert!(!body.contains(sentinel), "{body}");
		assert!(!body.contains(KEY), "{body}");
	}
	for path in [
		"/api/v1/healer/overview",
		"/api/v1/healer/library",
		"/api/v1/healer/queue",
		"/api/v1/healer/status",
	] {
		let answer = replay.get(path).await?.to_string();
		assert!(!answer.contains(sentinel), "{path}");
		assert!(!answer.contains(KEY), "{path}");
	}
	replay.finish().await
}

#[tokio::test]
async fn the_wanted_lists_are_the_apps_own_and_outlive_a_failed_read() -> TestResult {
	let mut state = SonarrState::new(KEY);
	state.series.push(show(1, &[(1, true), (2, false)]));
	season(&mut state, 1, 1, 4, 2, true);
	season(&mut state, 1, 2, 3, 0, false);
	// Monitored, no file, and not aired: the app lists it, healer's own reading does not
	let mut ahead = mock::episode(10_105, 1, 1, 5, None);
	ahead["airDateUtc"] = json!("2099-01-01T00:00:00Z");
	ahead["airDate"] = json!("2099-01-01");
	state.episodes.push(ahead);
	let mut setup = Setup::new(state);
	setup.radarr.movies = vec![
		mock_radarr::movie(1, "Invented Movie One", Some(1)),
		mock_radarr::movie(2, "Invented Movie Two", None),
		{
			let mut announced = mock_radarr::movie(3, "Invented Movie Three", None);
			announced["status"] = json!("announced");
			announced["isAvailable"] = json!(false);
			announced["inCinemas"] = json!("2099-01-01T00:00:00Z");
			announced["digitalRelease"] = json!("2099-03-01T00:00:00Z");
			announced["physicalRelease"] = json!("2099-04-01T00:00:00Z");
			announced["year"] = json!(2099);
			announced
		},
	];
	let replay = Replay::start("wanted", setup).await?;

	replay.pass().await?;

	let expected = json!([
		{ "app": "radarr", "kind": "movie", "ids": [2, 3], "staleSince": null },
		{ "app": "sonarr", "kind": "episode", "ids": [10_103, 10_104, 10_105], "staleSince": null },
	]);
	let library = replay.get("/api/v1/healer/library").await?;
	assert_eq!(library["wanted"], expected);
	assert_eq!(library["totals"]["wantedStale"], false);
	assert_eq!(count(&replay.overview().await?, "missing"), 5);
	// Healer's own reading counts the episode that has not aired out; the app lists it. The
	// published lists are the app's, the gauge tells the two apart
	let text = replay.registry.render();
	assert!(
		text.contains("octarr_healer_missing_mismatch 1\n"),
		"{text}"
	);

	replay
		.sonarr
		.inject("/api/v3/wanted/missing", Fault::ServerError(500));
	replay
		.radarr
		.inject("/api/v3/wanted/missing", Fault::ServerError(500));
	replay.wait(FULL);
	replay.pass().await?;

	let held_over = replay.get("/api/v1/healer/library").await?;
	let lists = held_over["wanted"].as_array().ok_or("wanted lists")?;
	assert_eq!(lists.len(), 2);
	for (list, before) in lists.iter().zip(expected.as_array().into_iter().flatten()) {
		assert_eq!(list["ids"], before["ids"]);
		assert!(list["staleSince"].is_i64());
	}
	assert_eq!(held_over["totals"]["wantedStale"], true);
	assert_eq!(count(&replay.overview().await?, "missing"), 5);
	replay.finish().await
}

/// A wanted list is kept apart from the inventory: an id the app lists that no inventory row
/// holds stays listed, and a list read in full and empty stays an empty list, over a restart
/// and a failed read after it.
#[tokio::test]
async fn a_wanted_list_keeps_what_the_inventory_lacks_and_an_empty_list_over_a_restart()
-> TestResult {
	let mut state = SonarrState::new(KEY);
	state.series.push(show(1, &[(1, true)]));
	season(&mut state, 1, 1, 3, 2, true);
	// Listed as wanted, and in no series' episodes: added after the episodes were read
	state.wanted_only.push(mock::episode(10_190, 1, 1, 9, None));
	let mut setup = Setup::new(state);
	// Every movie has its file: the list is read, and empty
	setup.radarr.movies = vec![mock_radarr::movie(1, "Invented Movie One", Some(1))];
	let replay = Replay::start("wanted-kept", setup).await?;
	replay.pass().await?;

	let expected = json!([
		{ "app": "radarr", "kind": "movie", "ids": [], "staleSince": null },
		{ "app": "sonarr", "kind": "episode", "ids": [10_103, 10_190], "staleSince": null },
	]);
	assert_eq!(
		replay.get("/api/v1/healer/library").await?["wanted"],
		expected
	);

	let replay = replay.restart().await?;
	// Before any pass, from what was saved
	assert_eq!(
		replay.get("/api/v1/healer/library").await?["wanted"],
		expected
	);

	// The first pass after the restart cannot read either list: both stay, marked stale
	replay
		.sonarr
		.inject("/api/v3/wanted/missing", Fault::ServerError(500));
	replay
		.radarr
		.inject("/api/v3/wanted/missing", Fault::ServerError(500));
	replay.pass().await?;
	let library = replay.get("/api/v1/healer/library").await?;
	let lists = library["wanted"].as_array().ok_or("wanted lists")?;
	assert_eq!(lists.len(), 2);
	for (list, before) in lists.iter().zip(expected.as_array().into_iter().flatten()) {
		assert_eq!(list["app"], before["app"]);
		assert_eq!(list["ids"], before["ids"]);
		assert!(list["staleSince"].is_i64(), "{list}");
	}
	assert_eq!(library["totals"]["wantedStale"], true);
	replay.finish().await
}

#[tokio::test]
async fn the_queue_and_client_reads_stay_within_their_request_budget() -> TestResult {
	let secret = "an-invented-secret-for-pacing";
	let mut state = SonarrState::new(KEY);
	// Seven pages of rows the app could not match, so every read walks the pages
	for n in 1..=1_600 {
		state.queue.push(row(n, None, None, None));
	}
	let mut setup = Setup::new(state);
	setup.settings.webhook_secret = Some(ConfigSecret::new(secret.to_owned()));
	let replay = Replay::start("budget", setup).await?;
	// The first walk sees the list move and walks again: those requests count too
	replay
		.sonarr
		.inject_times("/api/v3/queue", Fault::ReorderPages, 1);
	// A client that refuses once and is asked again: the retry counts too
	replay
		.qbittorrent
		.inject_times("/api/v2/sync/maindata", Fault::ServerError(503), 1);

	let mut complete = false;
	for minute in 0..30 {
		if minute % 4 == 3 {
			// A webhook's refresh, six seconds after the pass before it, and another after
			// that: no minute is excused
			replay
				.post(
					"/api/v1/healer/webhooks/sonarr",
					Some(secret),
					br#"{"eventType":"Grab"}"#.to_vec(),
				)
				.await?;
			replay.pass_then(6_000).await?;
			replay.pass_then(6_000).await?;
		}
		replay.pass().await?;
		let queue = replay.get("/api/v1/healer/queue").await?;
		complete |=
			queue["rows"].as_array().map(Vec::len) == Some(1_600) && queue["staleSince"].is_null();
	}
	assert!(complete, "the whole queue was never read in full");

	let budget = usize::try_from(QUEUE_REQUESTS_PER_MINUTE)?;
	let sources = [
		(
			TentacleId::new(Kind::Sonarr, "sonarr"),
			replay.sonarr.requests_to("/api/v3/queue").len(),
		),
		(
			TentacleId::new(Kind::Radarr, "radarr"),
			replay.radarr.requests_to("/api/v3/queue").len(),
		),
		(
			TentacleId::new(Kind::QBittorrent, "qbittorrent"),
			replay.qbittorrent.requests().len(),
		),
	];
	for (id, seen) in sources {
		let sent = replay.pacer.sent(&id);
		// Every request the app saw went through the pacer
		assert_eq!(sent.len(), seen, "{id}");
		assert!(sent.len() > budget, "{id}: {sent:?}");
		for (at, first) in sent.iter().enumerate() {
			let within = sent
				.iter()
				.skip(at)
				.take_while(|later| **later - first < 60_000)
				.count();
			assert!(within <= budget, "{id}: {within} from {first}: {sent:?}");
		}
	}
	replay.finish().await
}

/// Two libraries that hang are waited for side by side, each for its own budget, and the queue
/// is read all the same. The budgets are short and the clock real, as in the failure replay.
#[tokio::test]
async fn two_slow_libraries_do_not_hold_up_the_queue() -> TestResult {
	let mut state = SonarrState::new(KEY);
	for n in 1..=4 {
		state.queue.push(row(n, None, None, None));
	}
	let mut setup = Setup::new(state);
	setup.budgets = ReadBudgets {
		library: Duration::from_secs(2),
		queue: Duration::from_secs(2),
	};
	let replay = Replay::start("slow", setup).await?;
	replay.sonarr.inject("/api/v3/series", Fault::Timeout);
	replay.radarr.inject("/api/v3/movie", Fault::Timeout);
	let started = std::time::Instant::now();

	replay.pass().await?;

	let took = started.elapsed();
	assert!(took < Duration::from_millis(3_500), "{took:?}");
	let overview = replay.overview().await?;
	assert_eq!(app(&overview, "sonarr")?["reach"], "timeout");
	assert_eq!(app(&overview, "radarr")?["reach"], "timeout");
	let queue = replay.get("/api/v1/healer/queue").await?;
	assert_eq!(queue["rows"].as_array().map(Vec::len), Some(4));
	assert_eq!(queue["staleSince"], Value::Null);
	replay.finish().await
}

#[tokio::test]
async fn a_burst_of_webhooks_is_one_read_of_the_app_it_names() -> TestResult {
	let secret = "an-invented-secret-for-bursts";
	let mut setup = Setup::new(gapped_library().0);
	setup.settings.webhook_secret = Some(ConfigSecret::new(secret.to_owned()));
	let replay = Replay::start("burst", setup).await?;
	replay.pass().await?;
	replay.sonarr.forget_requests();
	replay.radarr.forget_requests();
	let path = "/api/v1/healer/webhooks/sonarr";

	// The window holds 20 calls an app, every one of them taken
	assert_eq!(crate::service::WEBHOOK_CALLS_PER_WINDOW, 20);
	for call in 1..=20 {
		let (status, _) = replay
			.post(path, Some(secret), br#"{"eventType":"Grab"}"#.to_vec())
			.await?;
		assert_eq!(status, 202, "call {call}");
	}
	// The 21st is told to slow down, before its secret is looked at
	let (status, _) = replay
		.post(path, Some(secret), br#"{"eventType":"Grab"}"#.to_vec())
		.await?;
	assert_eq!(status, 429);
	let (status, _) = replay
		.post(path, Some("not-the-secret"), b"{}".to_vec())
		.await?;
	assert_eq!(status, 429);
	replay.pass().await?;

	assert_eq!(replay.sonarr.requests_to("/api/v3/series").len(), 1);
	assert_eq!(replay.radarr.requests_to("/api/v3/movie").len(), 0);
	assert_eq!(replay.overview().await?["lastPass"]["kind"], "full");

	replay.finish().await
}

/// The value of the series `name` in the rendered metrics.
fn metric(text: &str, name: &str) -> Option<f64> {
	text.lines()
		.find_map(|line| line.strip_prefix(name)?.trim().parse().ok())
}

#[tokio::test]
#[expect(
	clippy::too_many_lines,
	reason = "Every app the healer reaches, its requests counted and compared"
)]
async fn the_request_metrics_are_the_tentacles_own_counts() -> TestResult {
	let (state, _, _) = gapped_library();
	let replay = Replay::start("traffic", Setup::new(state)).await?;

	replay.pass().await?;
	replay.pass().await?;

	let text = replay.registry.render();
	for (name, sent) in [
		("sonarr", replay.sonarr.requests().len()),
		("radarr", replay.radarr.requests().len()),
		("prowlarr", replay.prowlarr.requests().len()),
		("qbittorrent", replay.qbittorrent.requests().len()),
	] {
		let read = metric(
			&text,
			&format!("octarr_healer_tentacle_reads_total{{app=\"{name}\"}}"),
		);
		#[expect(
			clippy::cast_precision_loss,
			reason = "A few hundred requests read the same as a float"
		)]
		let sent = sent as f64;
		assert_eq!(read, Some(sent), "{name}");
		assert_eq!(
			metric(
				&text,
				&format!("octarr_healer_tentacle_writes_total{{app=\"{name}\"}}"),
			),
			Some(0.0),
			"{name}"
		);
	}

	// A write the audit counted shows in the write series, which the alert reads
	let metrics = replay
		.healer
		.shared
		.metrics
		.lock()
		.map_err(|_| "metrics lock")?
		.clone()
		.ok_or("metrics")?;
	let mut sent = crate::traffic::of(&replay.apps);
	if let Some(qbittorrent) = sent.get_mut("qbittorrent") {
		*qbittorrent = Traffic {
			reads: qbittorrent.reads,
			writes: qbittorrent.writes + 2,
		};
	}
	metrics.sent(|| sent);
	assert_eq!(
		metric(
			&replay.registry.render(),
			"octarr_healer_tentacle_writes_total{app=\"qbittorrent\"}",
		),
		Some(2.0)
	);

	// The apps the healer only watches the health of are counted too, in both families
	let vpn =
		octarr_mocks::gluetun::start(octarr_mocks::gluetun::GluetunState::example(KEY)).await?;
	let solver =
		octarr_mocks::flaresolverr::start(octarr_mocks::flaresolverr::FlareSolverrState::example())
			.await?;
	let alerts = octarr_mocks::ntfy::start(octarr_mocks::ntfy::NtfyState::example(KEY)).await?;
	let connector = Connector::new()?;
	let gluetun = Arc::new(octarr_tentacles::gluetun::Gluetun::new(
		&connector,
		"vpn",
		octarr_tentacles::gluetun::Gluetun::settings(
			&vpn.url(),
			octarr_tentacles::gluetun::Auth::ApiKey(Secret::new(KEY)),
		)?,
		octarr_tentacles::gluetun::Options::default(),
	));
	let flaresolverr = Arc::new(octarr_tentacles::flaresolverr::FlareSolverr::new(
		&connector,
		"solver",
		octarr_tentacles::flaresolverr::FlareSolverr::settings(&solver.url())?,
		octarr_tentacles::flaresolverr::Options::default(),
	));
	let ntfy = Arc::new(octarr_tentacles::ntfy::Ntfy::new(
		&connector,
		"alerts",
		octarr_tentacles::ntfy::Ntfy::settings(
			&alerts.url(),
			octarr_tentacles::ntfy::Auth::Token(Secret::new(KEY)),
		)?,
		octarr_tentacles::ntfy::Options::default(),
	));
	let deadline = Instant::now() + Duration::from_secs(5);
	gluetun.probe(deadline).await;
	flaresolverr.probe(deadline).await;
	ntfy.probe(deadline).await;
	let apps = replay
		.apps
		.clone()
		.with("vpn", gluetun)
		.with("solver", flaresolverr)
		.with("alerts", ntfy);
	replay.services.apply(&apps, &BTreeSet::new());

	let text = replay.registry.render();
	for (name, sent) in [
		("vpn", vpn.requests().len()),
		("solver", solver.requests().len()),
		("alerts", alerts.requests().len()),
	] {
		assert!(sent > 0, "{name}");
		#[expect(
			clippy::cast_precision_loss,
			reason = "A few requests read the same as a float"
		)]
		let sent = sent as f64;
		assert_eq!(
			metric(
				&text,
				&format!("octarr_healer_tentacle_reads_total{{app=\"{name}\"}}"),
			),
			Some(sent),
			"{name}: {text}"
		);
		assert_eq!(
			metric(
				&text,
				&format!("octarr_healer_tentacle_writes_total{{app=\"{name}\"}}"),
			),
			Some(0.0),
			"{name}"
		);
	}
	replay.finish().await
}

#[tokio::test]
#[expect(
	clippy::too_many_lines,
	reason = "Every source the pass reads, set up and then asked about"
)]
async fn the_media_server_and_the_requests_are_read_against_the_libraries() -> TestResult {
	let (mut state, _, _) = gapped_library();
	state.root_folders = vec![json!({
		"id": 1,
		"path": "/srv/invented/shows",
		"accessible": true,
	})];
	state.tags = vec![json!({ "id": 1, "label": "invented" })];
	let mut setup = Setup::new(state);
	// The list leaves out the first movie's file, which the file list then has
	let mut bare = mock_radarr::movie(1, "Invented Movie One", Some(1));
	bare["movieFile"] = Value::Null;
	setup.radarr.movies = vec![
		bare,
		mock_radarr::movie(2, "Invented Movie Two", Some(2)),
		mock_radarr::movie(3, "Invented Movie Three", None),
	];
	setup.radarr.movie_files = vec![mock_radarr::movie_file(1, 1)];

	let mut jellyfin = JellyfinState::new(KEY);
	let movies = mock_jellyfin::id(1);
	let shows = mock_jellyfin::id(2);
	jellyfin.virtual_folders = vec![
		mock_jellyfin::virtual_folder(&movies, "Movies", "movies", "/srv/invented/movies"),
		mock_jellyfin::virtual_folder(&shows, "Shows", "tvshows", "/srv/invented/shows"),
	];
	// The first movie is listed; the second, with its file, is not yet
	jellyfin.items.push(mock_jellyfin::movie(
		&mock_jellyfin::id(10),
		&movies,
		"Invented Movie One",
		9_200_001,
	));
	let series = mock_jellyfin::series(&mock_jellyfin::id(20), &shows, "Invented Show 1", 1);
	let season_one = mock_jellyfin::season(&mock_jellyfin::id(21), &series, 4);
	let mut listed = mock_jellyfin::episode(&mock_jellyfin::id(22), &season_one, 1);
	// Sonarr's mock gives an episode TheTVDB id 8,000,000 and its own id
	listed["ProviderIds"] = json!({ "Tvdb": (8_000_000 + 10_401).to_string() });
	jellyfin.items.extend([series, season_one, listed]);
	setup.jellyfin = Some(jellyfin);

	let mut seerr = SeerrState::new(KEY);
	let asker = mock_seerr::user(1, "Invented Asker");
	let held = mock_seerr::media(1, "movie", 9_200_002, 5);
	let absent = mock_seerr::media(2, "movie", 4_242, 3);
	let mut show = mock_seerr::media(3, "tv", 70_001, 5);
	show["tvdbId"] = json!(900_001);
	let pending = mock_seerr::media(4, "movie", 4_343, 2);
	seerr.requests = vec![
		mock_seerr::request(1, &held, &asker, 2),
		mock_seerr::request(2, &absent, &asker, 2),
		mock_seerr::request(3, &show, &asker, 5),
		mock_seerr::request(4, &pending, &asker, 1),
	];
	setup.seerr = Some(seerr);
	let replay = Replay::start("surroundings", setup).await?;

	replay.pass().await?;

	let overview = replay.overview().await?;
	assert_eq!(count(&overview, "requestsApproved"), 3);
	assert_eq!(count(&overview, "requestsUnmatched"), 1);
	assert_eq!(app(&overview, "jellyfin")?["reach"], "up");
	assert_eq!(app(&overview, "seerr")?["reach"], "up");
	assert_eq!(replay.radarr.requests_to("/api/v3/moviefile").len(), 1);
	assert_eq!(
		texts(
			&replay,
			"SELECT app || ':' || id || ':' || coalesce(video_codec, '-') FROM healer_files
			WHERE app = 'radarr' ORDER BY id",
		)
		.await?
		.len(),
		2
	);
	let states = texts(
		&replay,
		"SELECT movie_id || ':' || state FROM healer_items WHERE app = 'radarr' ORDER BY movie_id",
	)
	.await?;
	let state_of = |id: &str| {
		states
			.iter()
			.find_map(|row| row.strip_prefix(&format!("{id}:")))
			.unwrap_or_default()
			.to_owned()
	};
	assert_eq!(state_of("2"), "imported", "{states:?}");
	assert!(
		matches!(state_of("1").as_str(), "visible" | "complete"),
		"{states:?}"
	);
	let snapshots = texts(
		&replay,
		"SELECT app || ' ' || name FROM healer_settings_snapshots ORDER BY 1",
	)
	.await?;
	for name in [
		"sonarr root_folders",
		"sonarr tags",
		"radarr root_folders",
		"radarr tags",
	] {
		assert!(
			snapshots.iter().any(|one| one == name),
			"{name}: {snapshots:?}"
		);
	}
	if let Some(jellyfin) = &replay.jellyfin {
		assert_eq!(jellyfin.writes().len(), 0);
	}
	if let Some(seerr) = &replay.seerr {
		assert_eq!(seerr.writes().len(), 0);
	}
	replay.finish().await
}
