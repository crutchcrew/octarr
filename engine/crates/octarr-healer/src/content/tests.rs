//! Library facets and details over an independently seeded mirror.

use super::{answers::*, *};
use octarr_core::db::{Database, DbOptions};

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn fixture() -> Result<(Database, std::path::PathBuf), Box<dyn std::error::Error>> {
	let path = std::env::temp_dir().join(format!("octarr-content-{}.db", uuid::Uuid::new_v4()));
	let db = Database::open(&path, DbOptions::default()).await?;
	db.migrate(&[crate::service::MIGRATIONS]).await?;
	db.write(|tx| {
  tx.execute_batch("INSERT INTO healer_apps (name,kind,reach,vpn,observed_at) VALUES ('tv','sonarr','up',0,1),('films','radarr','up',0,1);
  INSERT INTO healer_series (app,id,item_series,title,monitored,tvdb_id,runtime_minutes,quality_profile_id,series_type) VALUES ('tv',1,1,'Alpha Show',1,1,20,1,'standard'),('tv',2,2,'Beta Anime',1,2,20,1,'anime'),('tv',3,3,'Empty Show',0,3,0,1,'standard');
  INSERT INTO healer_seasons (app,series_id,number,monitored,episodes,aired,present,missing,queued,not_covered,not_due,overdue) VALUES ('tv',1,0,0,2,0,0,0,0,0,0,0),('tv',1,1,1,3,3,1,2,0,0,0,0),('tv',1,2,1,1,1,0,1,0,0,0,0);
  INSERT INTO healer_episodes (app,id,series_id,season,number,title,air_date,monitored,has_file,file_id) VALUES ('tv',11,1,1,1,'First',1,1,1,101),('tv',12,1,1,2,'Second',1,1,0,0),('tv',13,1,1,3,'Third',1,1,0,0),('tv',14,1,2,1,'Next season',1,1,0,0),('tv',15,1,0,1,'Ignored special',1,0,0,0),('tv',16,1,0,2,'Kept special',1,0,1,102),('tv',21,2,1,1,'Anime',1,1,0,0);
  INSERT INTO healer_files (app,kind,id,owner_id,size,quality,cutoff_unmet,resolution) VALUES ('tv','episode',101,11,300,'HD',0,'1080p');
  INSERT INTO healer_movies (app,id,item_movie,title,year,tmdb_id,monitored,has_file,file_id,minimum_availability,in_cinemas) VALUES ('films',1,1,'Alpha Movie',2020,1,1,1,0,'released',1),('films',2,2,'Zeta Missing',0,2,1,0,0,'released',1);
  INSERT INTO healer_transfers (client,id,name,state,progress_permille,size,downloaded,seeds,first_seen_at,last_observed_at,state_since,joined) VALUES ('client','pack','Season pack','downloading',500,1000,500,3,1,1,1,1);
  INSERT INTO healer_queue (app,id,kind,series_id,episode_id,movie_id,season,title,status,tracked_status,tracked_state,protocol,client_name,size,sizeleft,messages,first_seen_at,last_observed_at,transfer_client,transfer_id,link,absent_reads,cause) VALUES ('tv',1,'unknown',1,NULL,NULL,1,'Pack','downloading','ok','downloading','torrent','client',1000,500,'[\"hello\",\"hello\",\"a\",\"b\",\"c\",\"d\",\"the error\"]',1,1,'client','pack','joined',0,NULL),('films',2,'movie',NULL,NULL,1,NULL,'Upgrade','warning','warning','importBlocked','torrent','client',100,100,'[]',1,1,NULL,NULL,'pending',0,'F-I9');")?;
  Ok::<_,DbError>(())
 }).await?;
	Ok((db, path))
}
async fn close(db: Database, path: std::path::PathBuf) -> TestResult {
	db.close().await?;
	std::fs::remove_file(path)?;
	Ok(())
}

#[test]
fn content_query_falls_back_and_bounds_search() {
	let Asked { tab, query: q } =
		Asked::parse(Some("tab=oops&status=bad&page=-4&per=no&q=++Alpha+SHOW++"));
	assert_eq!(tab, None);
	assert_eq!(q.status, None);
	assert_eq!(q.page, 1);
	assert_eq!(q.per_page, 60);
	assert_eq!(q.q.as_deref(), Some("Alpha SHOW"));
	assert_eq!(Asked::parse(Some("per=999")).query.per_page, 200);
	assert_eq!(
		Asked::parse(Some(&format!("q={}", "é".repeat(201))))
			.query
			.q
			.map(|q| q.chars().count()),
		Some(200)
	);
	for s in status::STATUSES {
		let value = serde_json::to_string(&s).unwrap_or_default();
		let filter: Result<ContentFilter, _> = serde_json::from_str(&value);
		assert_eq!(filter.ok(), Some(status::filter(s)));
	}
}

/// Each tab's titles and, of those, the ones with an issue.
fn counts(answer: &ContentAnswer) -> Vec<(i64, i64)> {
	answer.tabs.iter().map(|t| (t.count, t.issues)).collect()
}

#[tokio::test]
async fn content_without_a_tab_lands_on_the_first_with_a_match() -> TestResult {
	let (db, path) = fixture().await?;
	let scope = db.confined_for_tests("healer");
	for (asked, tab) in [
		("q=beta", ContentTab::Anime),
		("status=downloading", ContentTab::Shows),
		("tab=movies&q=beta", ContentTab::Movies),
		("q=nothing", ContentTab::Movies),
	] {
		let answer = read::list(&scope, Asked::parse(Some(asked))).await?;
		assert_eq!(answer.query.tab, tab, "{asked}");
	}
	db.write(|tx| {
		tx.execute("DELETE FROM healer_movies", [])?;
		Ok::<_, DbError>(())
	})
	.await?;
	// A tab nothing is in is not offered, unless it is the one asked for
	let left = read::list(&scope, Asked::parse(None)).await?;
	assert_eq!(left.query.tab, ContentTab::Shows);
	assert_eq!(left.tabs.len(), 2);
	let none = read::list(&scope, Asked::parse(Some("tab=movies"))).await?;
	assert_eq!(none.tabs.len(), 3);
	assert_eq!(none.matched, 0);
	close(db, path).await
}

#[tokio::test]
async fn content_facets_filters_search_and_paging() -> TestResult {
	let (db, path) = fixture().await?;
	let scope = db.confined_for_tests("healer");
	let all = read::list(&scope, Asked::parse(None)).await?;
	assert_eq!(all.query.tab, ContentTab::Movies);
	assert_eq!(all.matched, 2);
	assert_eq!(counts(&all), [(2, 1), (2, 0), (1, 0)]);
	assert_eq!(all.titles[0].title, "Alpha Movie");
	assert_eq!(all.titles[0].status, ContentStatus::Available);
	assert_eq!(all.titles[0].issues, 1);
	let missing = read::list(&scope, Asked::parse(Some("tab=shows&status=missing"))).await?;
	assert_eq!(missing.matched, 1);
	// The issues of a tab are told whatever status is selected
	assert_eq!(counts(&missing), [(1, 1), (1, 0), (1, 0)]);
	let issues = read::list(&scope, Asked::parse(Some("status=issues"))).await?;
	assert_eq!(issues.matched, 1);
	let shows = read::list(&scope, Asked::parse(Some("tab=shows&q=SHOW+alpha"))).await?;
	assert_eq!(shows.matched, 1);
	assert_eq!(counts(&shows), [(0, 0), (1, 0), (0, 0)]);
	let anime = read::list(&scope, Asked::parse(Some("tab=anime"))).await?;
	assert_eq!(anime.titles[0].title, "Beta Anime");
	let page = read::list(&scope, Asked::parse(Some("tab=movies&per=1&page=999"))).await?;
	assert_eq!(page.pages, 2);
	assert_eq!(page.query.page, 2);
	assert_eq!(page.titles[0].title, "Zeta Missing");
	let empty = read::list(&scope, Asked::parse(Some("status=failed"))).await?;
	assert_eq!(empty.matched, 0);
	assert_eq!(
		empty
			.statuses
			.iter()
			.find(|s| s.status == ContentFilter::Failed)
			.map(|s| s.count),
		Some(0)
	);
	db.write(|tx| {
		tx.execute("DELETE FROM healer_queue WHERE app='tv'", [])?;
		Ok::<_, DbError>(())
	})
	.await?;
	let partial = read::list(&scope, Asked::parse(Some("tab=shows&status=partial"))).await?;
	assert_eq!(partial.matched, 1);
	assert_eq!(partial.titles[0].status, ContentStatus::Partial);
	let available = read::list(&scope, Asked::parse(Some("status=available"))).await?;
	assert_eq!(available.matched, 1);
	close(db, path).await
}

#[tokio::test]
async fn content_detail_counts_shared_packs_upgrades_and_specials() -> TestResult {
	let (db, path) = fixture().await?;
	let scope = db.confined_for_tests("healer");
	let detail = read::detail(&scope, "tv".into(), ContentKind::Series, 1)
		.await?
		.ok_or("missing series")?;
	assert_eq!(detail.title.status, ContentStatus::Downloading);
	assert_eq!(detail.title.downloads.len(), 1);
	assert_eq!(
		detail.title.downloads[0].messages,
		["hello", "a", "b", "c", "d"]
	);
	// An episode has every message, the app's own error at the end included
	assert_eq!(
		detail.seasons[1].episodes[1].downloads[0]
			.messages
			.last()
			.map(String::as_str),
		Some("the error")
	);
	assert_eq!(detail.title.downloads[0].cause, None);
	let movie = read::detail(&scope, "films".into(), ContentKind::Movie, 1)
		.await?
		.ok_or("missing movie")?;
	assert_eq!(movie.title.downloads[0].cause.as_deref(), Some("F-I9"));
	assert_eq!(
		movie.title.downloads[0].problem.as_deref(),
		Some("The video is packed inside an archive")
	);
	assert_eq!(detail.title.downloads[0].progress, 500);
	assert_eq!(detail.title.aired, 5);
	assert_eq!(detail.title.present, 2);
	assert_eq!(
		detail.seasons.iter().map(|s| s.number).collect::<Vec<_>>(),
		[2, 1, 0]
	);
	assert_eq!(
		detail.seasons[1].episodes[1].status,
		ContentStatus::Downloading
	);
	assert_eq!(
		detail.seasons[1].episodes[0]
			.file
			.as_ref()
			.and_then(|f| f.resolution.as_deref()),
		Some("1080p")
	);
	assert_eq!(detail.seasons[2].episodes.len(), 2);
	assert_eq!(
		detail.seasons[2]
			.statuses
			.iter()
			.map(|c| c.count)
			.sum::<i64>(),
		1
	);
	let movie = read::detail(&scope, "films".into(), ContentKind::Movie, 1)
		.await?
		.ok_or("missing movie")?;
	assert_eq!(movie.title.status, ContentStatus::Available);
	assert_eq!(movie.title.issues, 1);
	assert!(movie.movie.is_some_and(|m| m.issue));
	assert!(
		read::detail(&scope, "unknown".into(), ContentKind::Movie, 1)
			.await?
			.is_none()
	);
	close(db, path).await
}

#[tokio::test]
async fn content_leaves_out_removed_apps_and_says_which_answers_are_old() -> TestResult {
	let (db, path) = fixture().await?;
	let scope = db.confined_for_tests("healer");
	db.write(|tx| {
		tx.execute(
			"UPDATE healer_apps SET library_stale_since = 1 WHERE name = 'tv'",
			[],
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	let show = read::detail(&scope, "tv".into(), ContentKind::Series, 1)
		.await?
		.ok_or("missing series")?;
	let movie = read::detail(&scope, "films".into(), ContentKind::Movie, 1)
		.await?
		.ok_or("missing movie")?;
	assert!(show.library_stale);
	assert!(!movie.library_stale);
	db.write(|tx| {
		tx.execute("DELETE FROM healer_apps WHERE name = 'tv'", [])?;
		Ok::<_, DbError>(())
	})
	.await?;
	let left = read::list(&scope, Asked::parse(None)).await?;
	assert_eq!(left.matched, 2);
	assert!(left.titles.iter().all(|title| title.app == "films"));
	assert!(
		read::detail(&scope, "tv".into(), ContentKind::Series, 1)
			.await?
			.is_none()
	);
	close(db, path).await
}

#[tokio::test]
async fn a_show_with_an_issue_says_why_without_a_download() -> TestResult {
	let (db, path) = fixture().await?;
	let scope = db.confined_for_tests("healer");
	db.write(|tx| {
		tx.execute_batch(
			"DELETE FROM healer_queue;
			INSERT INTO healer_items (key, kind, app, episode_id, state, missing, overdue, cause,
					explanation, first_seen_at, state_since, last_observed_at)
				VALUES ('k', 'episode', 'tv', 12, 'wanted', 1, 1, 'F-S1', 'No search ran in time.', 1, 1, 1);",
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	let shows = read::list(&scope, Asked::parse(Some("tab=shows&status=issues"))).await?;
	assert_eq!(shows.matched, 1);
	assert_eq!(
		shows.titles[0].note.as_deref(),
		Some("No search ran in time.")
	);
	assert_eq!(shows.titles[0].cause.as_deref(), Some("F-S1"));
	close(db, path).await
}

#[tokio::test]
async fn a_pack_with_a_row_for_each_episode_keeps_what_is_wrong_with_any() -> TestResult {
	let (db, path) = fixture().await?;
	let scope = db.confined_for_tests("healer");
	db.write(|tx| {
		tx.execute_batch(
			"UPDATE healer_queue SET kind = 'episode', episode_id = 12, messages = '[]' WHERE id = 1;
			INSERT INTO healer_queue (app,id,kind,series_id,episode_id,season,title,status,tracked_status,tracked_state,protocol,client_name,size,sizeleft,messages,first_seen_at,last_observed_at,transfer_client,transfer_id,link,absent_reads,cause)
				VALUES ('tv',3,'episode',1,13,1,'Pack','downloading','warning','importBlocked','torrent','client',1000,500,'[\"no video\"]',1,1,'client','pack','joined',0,'F-I9');",
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	let show = read::detail(&scope, "tv".into(), ContentKind::Series, 1)
		.await?
		.ok_or("missing series")?;
	assert_eq!(show.title.downloads.len(), 1);
	assert_eq!(show.title.downloads[0].cause.as_deref(), Some("F-I9"));
	assert_eq!(show.title.downloads[0].messages, ["no video"]);
	close(db, path).await
}

#[tokio::test]
async fn a_pack_no_client_is_joined_to_is_one_download() -> TestResult {
	let (db, path) = fixture().await?;
	let scope = db.confined_for_tests("healer");
	db.write(|tx| {
		tx.execute_batch(
			"DELETE FROM healer_queue;
			INSERT INTO healer_queue (app,id,kind,series_id,episode_id,season,title,status,tracked_status,tracked_state,download_id,protocol,client_name,size,sizeleft,messages,first_seen_at,last_observed_at,link,absent_reads)
				VALUES ('tv',1,'episode',1,12,1,'Pack','downloading','ok','downloading','nzb','usenet','sab',1000,500,'[]',1,1,'pending',0),
					('tv',2,'episode',1,13,1,'Pack','downloading','ok','downloading','nzb','usenet','sab',1000,500,'[]',1,1,'pending',0);",
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	let show = read::detail(&scope, "tv".into(), ContentKind::Series, 1)
		.await?
		.ok_or("missing series")?;
	assert_eq!(show.title.downloads.len(), 1);
	close(db, path).await
}

#[tokio::test]
async fn a_failed_download_no_episode_carries_is_the_shows_issue() -> TestResult {
	let (db, path) = fixture().await?;
	let scope = db.confined_for_tests("healer");
	db.write(|tx| {
		tx.execute_batch(
			"UPDATE healer_queue SET series_id = 3, season = NULL, tracked_state = 'importBlocked' WHERE id = 1;",
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	let shows = read::list(&scope, Asked::parse(Some("tab=shows&status=issues"))).await?;
	assert_eq!(shows.matched, 1);
	assert_eq!(shows.titles[0].title, "Empty Show");
	assert_eq!(shows.titles[0].issues, 1);
	close(db, path).await
}

#[test]
fn a_credential_that_is_one_of_the_engines_words_leaves_them_alone() {
	let apps = octarr_core::apps::Apps::new().with_secrets(["miss", "movie", "0"]);
	let reference = octarr_tentacles::download::transfer_reference("client", "pack");
	let mut value = serde_json::json!({
		"status": "missing",
		"tab": "movies",
		"kind": "movie",
		"reference": reference,
		"note": "a miss",
		"title": { "status": "miss" },
	});
	crate::explain::scrubbed(apps.redactor(), &mut value, is_own);
	assert_eq!(value["status"], "missing");
	assert_eq!(value["tab"], "movies");
	assert_eq!(value["kind"], "movie");
	assert_eq!(value["reference"], reference);
	assert_ne!(value["note"], "a miss");
	assert_ne!(value["title"]["status"], "miss");
}
