//! A mock Bazarr: the read side of its API that octarr's tentacle uses, and the search for one
//! subtitle it sends.
//!
//! The records are JSON values in Bazarr's own shape, so a test can bend one any way it likes:
//! `episode["subtitles"] = json!([])`. The functions below build records that hold every field
//! the real app sends for them, with invented content. The shapes follow the response models
//! under `bazarr/api` in Bazarr's source at the tag `v1.6.3`.
//!
//! A search finds a subtitle only where the state [offers](BazarrState::offer) one: then the
//! episode or the movie has it and no longer lacks it. Like the real app, the mock answers 204
//! whether it found one or not.

use std::io;
use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Extension, Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::{self, App, Fault, Mock, lock};

/// The header Bazarr reads its API key from.
const API_KEY_HEADER: &str = "x-api-key";

/// What the mock serves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BazarrState {
	/// The API key a request must carry in `X-API-KEY`.
	pub api_key: String,
	/// The version `system/status` reports.
	pub version: String,
	/// The episodes of every series, as `EpisodeGetResponse` values.
	pub episodes: Vec<Value>,
	/// The movies, as `movies_data_model` values.
	pub movies: Vec<Value>,
	/// The episodes that lack subtitles, as `wanted_episodes_data_model` values. The real app
	/// works this list out from the episodes; the mock lists whatever is here.
	pub wanted_episodes: Vec<Value>,
	/// The movies that lack subtitles, as `wanted_movies_data_model` values.
	pub wanted_movies: Vec<Value>,
	/// What Bazarr did to the subtitles of episodes, newest first, as
	/// `history_episodes_data_model` values.
	pub episode_history: Vec<Value>,
	/// What Bazarr did to the subtitles of movies, newest first, as `history_movies_data_model`
	/// values.
	pub movie_history: Vec<Value>,
	/// The subtitles a search would find, each for one episode or movie and one language code.
	/// A search that finds one takes it from here.
	pub offers: Vec<(Offer, String)>,
	/// How far the wanted lists have been moved by [`Fault::ReorderPages`].
	#[serde(skip)]
	moved: usize,
}

/// What a subtitle [offered](BazarrState::offer) to a search is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Offer {
	/// The episode with this Sonarr id.
	Episode(i64),
	/// The movie with this Radarr id.
	Movie(i64),
}

impl BazarrState {
	/// An empty Bazarr 1.6 that takes `api_key`.
	#[must_use]
	pub fn new(api_key: &str) -> Self {
		Self {
			api_key: api_key.to_owned(),
			version: "1.6.3".to_owned(),
			..Self::default()
		}
	}

	/// One series with two episodes and one movie.
	///
	/// - Episode 101 has an English subtitle file and an English track inside the video, and
	///   lacks nothing. Bazarr downloaded the file.
	/// - Episode 102 has no subtitle and lacks English and forced French.
	/// - Movie 7 has an English subtitle for the hearing impaired, which Bazarr downloaded and
	///   then upgraded, and lacks French.
	#[must_use]
	pub fn example(api_key: &str) -> Self {
		let mut state = Self::new(api_key);
		let mut first = episode(1, 101, 1, 1, "Example Pilot");
		first["subtitles"] = json!([
			subtitle("en", "English", None),
			subtitle(
				"en",
				"English",
				Some("/tv/Example Show/Season 01/Example Show - S01E01.en.srt")
			),
		]);
		let mut second = episode(1, 102, 1, 2, "Example Second");
		let mut forced_french = language("fr", "French");
		forced_french["forced"] = json!(true);
		second["missing_subtitles"] = json!([language("en", "English"), forced_french]);
		let mut film = movie(7, "Example Movie");
		let mut for_hearing_impaired = subtitle(
			"en",
			"English",
			Some("/movies/Example Movie (2030)/Example Movie (2030).en.hi.srt"),
		);
		for_hearing_impaired["hi"] = json!(true);
		film["subtitles"] = json!([for_hearing_impaired]);
		film["missing_subtitles"] = json!([language("fr", "French")]);
		let mut upgrade = movie_history_event(7, "Example Movie", 3);
		upgrade["language"]["hi"] = json!(true);
		let mut download = movie_history_event(7, "Example Movie", 1);
		download["language"]["hi"] = json!(true);
		download["timestamp"] = json!("2 days ago");
		download["parsed_timestamp"] = json!("01/29/30 08:00:00");

		state.wanted_episodes = vec![wanted_episode(&second, "Example Show")];
		state.wanted_movies = vec![wanted_movie(&film)];
		state.episode_history = vec![episode_history_event(1, 101, "Example Show", 1)];
		state.movie_history = vec![upgrade, download];
		state.episodes = vec![first, second];
		state.movies = vec![film];

		state
	}

	/// Makes a search for `language`, a code such as `fr`, find a subtitle for `to`: the next
	/// search for it saves one beside the file.
	pub fn offer(&mut self, to: Offer, language: &str) {
		self.offers.push((to, language.to_owned()));
	}

	/// Takes the offer of a subtitle in `language` for `to`, if there is one.
	fn take_offer(&mut self, to: Offer, language: &str) -> bool {
		let at = self
			.offers
			.iter()
			.position(|(offered, code)| *offered == to && code == language);

		at.map(|at| self.offers.remove(at)).is_some()
	}
}

/// `record` with a subtitle in `language` saved beside its file, and that language, without
/// flags, gone from what it lacks.
fn found(record: &mut Value, language: &str) {
	let video = record["path"].as_str().unwrap_or_default();
	let stem = video.rsplit_once('.').map_or(video, |(stem, _)| stem);
	let path = format!("{stem}.{language}.srt");
	let name = name_of(language);

	if let Some(subtitles) = record["subtitles"].as_array_mut() {
		subtitles.push(subtitle(language, name, Some(&path)));
	} else {
		record["subtitles"] = json!([subtitle(language, name, Some(&path))]);
	}

	if let Some(missing) = record["missing_subtitles"].as_array_mut() {
		missing.retain(|lacked| {
			lacked["code2"] != json!(language)
				|| lacked["forced"] == json!(true)
				|| lacked["hi"] == json!(true)
		});
	}
}

/// The English name of the few languages the fixtures use.
fn name_of(code2: &str) -> &'static str {
	match code2 {
		"en" => "English",
		"fr" => "French",
		"de" => "German",
		_ => "Unknown",
	}
}

/// A subtitle language without flags, as Bazarr writes one a file lacks or got.
#[must_use]
pub fn language(code2: &str, name: &str) -> Value {
	json!({
		"name": name,
		"code2": code2,
		"code3": code3(code2),
		"forced": false,
		"hi": false,
	})
}

/// A subtitle a video file has: a file at `path`, or a track inside the video for `None`.
#[must_use]
pub fn subtitle(code2: &str, name: &str, path: Option<&str>) -> Value {
	json!({
		"name": name,
		"code2": code2,
		"code3": code3(code2),
		"path": path,
		"forced": false,
		"hi": false,
		"file_size": if path.is_some() { 48_213 } else { 0 },
		"embedded_track_id": if path.is_some() { Value::Null } else { json!(2) },
		"id": Value::Null,
	})
}

/// The three-letter code of the few languages the fixtures use.
fn code3(code2: &str) -> &'static str {
	match code2 {
		"en" => "eng",
		"fr" => "fra",
		"de" => "deu",
		_ => "und",
	}
}

/// A monitored episode with English audio, no subtitles and none missing.
#[must_use]
pub fn episode(series_id: i64, episode_id: i64, season: i64, number: i64, title: &str) -> Value {
	json!({
		"audio_language": [{ "name": "English", "code2": "en", "code3": "eng" }],
		"episode": number,
		"missing_subtitles": [],
		"monitored": true,
		"path": format!(
			"/tv/Example Show/Season {season:02}/Example Show - S{season:02}E{number:02}.mkv"
		),
		"season": season,
		"sonarrEpisodeId": episode_id,
		"sonarrSeriesId": series_id,
		"subtitles": [],
		"title": title,
		"sceneName": format!("Example.Show.S{season:02}E{number:02}.1080p.WEB.h264-EXAMPLE"),
	})
}

/// A monitored movie with English audio, no subtitles and none missing.
#[must_use]
pub fn movie(radarr_id: i64, title: &str) -> Value {
	json!({
		"alternativeTitles": [],
		"audio_language": [{ "name": "English", "code2": "en", "code3": "eng" }],
		"created_at_timestamp": "2030-01-01 00:00:00",
		"fanart": format!("/images/movies/MediaCover/{radarr_id}/fanart.jpg"),
		"imdbId": "tt0000000",
		"missing_subtitles": [],
		"monitored": true,
		"overview": "An invented movie for tests.",
		"path": format!("/movies/{title} (2030)/{title} (2030).mkv"),
		"poster": format!("/images/movies/MediaCover/{radarr_id}/poster-500.jpg"),
		"profileId": 1,
		"radarrId": radarr_id,
		"sceneName": "Example.Movie.2030.1080p.WEB.h264-EXAMPLE",
		"subtitles": [],
		"tags": [],
		"title": title,
		"year": "2030",
	})
}

/// The entry of `episode` in the list of wanted episodes: it lacks what the episode lacks.
#[must_use]
pub fn wanted_episode(episode: &Value, series_title: &str) -> Value {
	json!({
		"seriesTitle": series_title,
		"episode_number": format!(
			"{}x{}",
			episode["season"].as_i64().unwrap_or(0),
			episode["episode"].as_i64().unwrap_or(0)
		),
		"episodeTitle": episode["title"],
		"missing_subtitles": episode["missing_subtitles"],
		"sonarrSeriesId": episode["sonarrSeriesId"],
		"sonarrEpisodeId": episode["sonarrEpisodeId"],
		"sceneName": episode["sceneName"],
		"tags": [],
		"seriesType": "standard",
	})
}

/// The entry of `movie` in the list of wanted movies: it lacks what the movie lacks.
#[must_use]
pub fn wanted_movie(movie: &Value) -> Value {
	json!({
		"title": movie["title"],
		"missing_subtitles": movie["missing_subtitles"],
		"radarrId": movie["radarrId"],
		"sceneName": movie["sceneName"],
		"tags": [],
	})
}

/// One thing Bazarr did to an English subtitle of an episode. `action` is the API's number: 1
/// for a download, 3 for an upgrade.
#[must_use]
pub fn episode_history_event(
	series_id: i64,
	episode_id: i64,
	series_title: &str,
	action: i64,
) -> Value {
	json!({
		"seriesTitle": series_title,
		"monitored": true,
		"episode_number": "1x1",
		"episodeTitle": "Example Pilot",
		"timestamp": "3 hours ago",
		"subs_id": "example-subs-1",
		"description": "English subtitles downloaded from exampleprovider with a score of 95.83%.",
		"sonarrSeriesId": series_id,
		"language": language("en", "English"),
		"score": "95.83%",
		"tags": [],
		"action": action,
		"subtitles_path": "/tv/Example Show/Season 01/Example Show - S01E01.en.srt",
		"sonarrEpisodeId": episode_id,
		"provider": "exampleprovider",
		"upgradable": false,
		"parsed_timestamp": "01/31/30 13:45:00",
		"blacklisted": false,
		"matches": ["series", "season", "episode", "release_group"],
		"dont_matches": ["hash"],
	})
}

/// One thing Bazarr did to an English subtitle of a movie. `action` is the API's number.
#[must_use]
pub fn movie_history_event(radarr_id: i64, title: &str, action: i64) -> Value {
	json!({
		"action": action,
		"title": title,
		"timestamp": "3 hours ago",
		"description": "English subtitles downloaded from exampleprovider with a score of 91.67%.",
		"radarrId": radarr_id,
		"monitored": true,
		"path": format!("/movies/{title} (2030)/{title} (2030).mkv"),
		"language": language("en", "English"),
		"tags": [],
		"score": "91.67%",
		"subs_id": "example-subs-2",
		"provider": "exampleprovider",
		"subtitles_path": format!("/movies/{title} (2030)/{title} (2030).en.srt"),
		"upgradable": true,
		"parsed_timestamp": "01/31/30 13:45:00",
		"blacklisted": false,
		"matches": ["title", "year", "release_group"],
		"dont_matches": ["hash"],
	})
}

/// A running mock Bazarr. It is a [`Mock`], plus a way to change what it serves.
#[derive(Debug)]
pub struct MockBazarr {
	mock: Mock,
	state: Arc<Mutex<BazarrState>>,
}

impl MockBazarr {
	/// The state the mock serves, to read or change while it runs.
	pub fn state(&self) -> MutexGuard<'_, BazarrState> {
		lock(&self.state)
	}
}

impl Deref for MockBazarr {
	type Target = Mock;

	fn deref(&self) -> &Mock {
		&self.mock
	}
}

/// Starts a mock Bazarr on a free loopback port.
pub async fn start(state: BazarrState) -> io::Result<MockBazarr> {
	start_on(SocketAddr::from(([127, 0, 0, 1], 0)), state).await
}

/// Starts a mock Bazarr on `listen`.
pub async fn start_on(listen: SocketAddr, state: BazarrState) -> io::Result<MockBazarr> {
	let api_key = state.api_key.clone();
	let state = Arc::new(Mutex::new(state));
	let routes = Router::new()
		.route("/api/system/status", get(system_status))
		.route("/api/episodes", get(episodes))
		.route("/api/movies", get(movies))
		.route("/api/episodes/wanted", get(wanted_episodes))
		.route("/api/movies/wanted", get(wanted_movies))
		.route("/api/episodes/history", get(episode_history))
		.route("/api/movies/history", get(movie_history))
		.route("/api/episodes/subtitles", patch(search_episode))
		.route("/api/movies/subtitles", patch(search_movie))
		.fallback(not_found)
		.with_state(Arc::clone(&state));
	let app = App {
		// An empty key never matches, as in Bazarr
		authorized: Box::new(move |headers: &HeaderMap| {
			!api_key.is_empty()
				&& headers
					.get(API_KEY_HEADER)
					.is_some_and(|value| value.as_bytes() == api_key.as_bytes())
		}),
		refusal: unauthorized,
		enum_keys: &["seriesType"],
	};

	Ok(MockBazarr {
		mock: server::start(listen, routes, app).await?,
		state,
	})
}

type Shared = State<Arc<Mutex<BazarrState>>>;
type Params = Query<Vec<(String, String)>>;

/// Bazarr's answer to a wrong key: the web framework's page for a 401.
fn unauthorized() -> Response {
	(
		StatusCode::UNAUTHORIZED,
		[(CONTENT_TYPE, "text/html; charset=utf-8")],
		"<!doctype html>\n<html lang=en>\n<title>401 Unauthorized</title>\n\
		 <h1>Unauthorized</h1>\n<p>The server could not verify that you are authorized to access \
		 the URL requested.</p>\n",
	)
		.into_response()
}

async fn not_found() -> Response {
	(
		StatusCode::NOT_FOUND,
		Json(json!({ "message": "The requested URL was not found on the server." })),
	)
		.into_response()
}

/// The numbers the parameter `name` was given, in order. Bazarr takes a list as the same
/// parameter repeated.
fn numbers(params: &[(String, String)], name: &str) -> Vec<i64> {
	params
		.iter()
		.filter(|(key, _)| key == name)
		.filter_map(|(_, value)| value.parse().ok())
		.collect()
}

/// The window of `records` that `start` and `length` ask for. Bazarr pages only for a length
/// above 0 and answers anything else with all it has.
fn window(mut records: Vec<Value>, params: &[(String, String)], moved: usize) -> Vec<Value> {
	let start = numbers(params, "start").first().copied().unwrap_or(0);
	let length = numbers(params, "length").first().copied().unwrap_or(-1);

	if !records.is_empty() {
		let total = records.len();
		records.rotate_left(moved % total);
	}

	if length <= 0 {
		return records;
	}

	records
		.into_iter()
		.skip(usize::try_from(start).unwrap_or(0))
		.take(usize::try_from(length).unwrap_or(0))
		.collect()
}

/// `records` with the newest id first, which is the order of Bazarr's wanted lists.
fn newest_first(mut records: Vec<Value>, id: &str) -> Vec<Value> {
	records.sort_by_key(|record| std::cmp::Reverse(record[id].as_i64().unwrap_or(0)));
	records
}

/// How far to move the wanted lists for this request: one more record each time the fault
/// applies.
fn moved(moved: &mut usize, fault: Option<Extension<Fault>>) -> usize {
	if matches!(fault, Some(Extension(Fault::ReorderPages))) {
		*moved += 1;
	}

	*moved
}

async fn system_status(State(state): Shared) -> Json<Value> {
	let state = lock(&state);

	Json(json!({
		"data": {
			"bazarr_version": state.version,
			"package_version": "",
			"sonarr_version": "4.0.15.2941",
			"radarr_version": "5.26.2.10099",
			"operating_system": "Linux-6.1.0-example-x86_64-with",
			"python_version": "3.12.0",
			"database_engine": "SQLite 3.45.0",
			"database_migration": "0123456789ab",
			"bazarr_directory": "/app/bazarr/bin",
			"bazarr_config_directory": "/config",
			"start_time": 1_893_456_000.25,
			"timezone": "Etc/UTC",
			"cpu_cores": 4,
		}
	}))
}

async fn episodes(State(state): Shared, Query(params): Params) -> Response {
	let state = lock(&state);
	let series = numbers(&params, "seriesid[]");
	let wanted = numbers(&params, "episodeid[]");
	let field = if wanted.is_empty() {
		"sonarrSeriesId"
	} else {
		"sonarrEpisodeId"
	};
	let ids = if wanted.is_empty() { series } else { wanted };

	if ids.is_empty() {
		return (
			StatusCode::NOT_FOUND,
			Json(json!("Series or Episode ID not provided")),
		)
			.into_response();
	}

	let records: Vec<Value> = state
		.episodes
		.iter()
		.filter(|record| record[field].as_i64().is_some_and(|id| ids.contains(&id)))
		.cloned()
		.collect();

	Json(json!({ "data": records })).into_response()
}

async fn movies(State(state): Shared, Query(params): Params) -> Json<Value> {
	let state = lock(&state);
	let ids = numbers(&params, "radarrid[]");
	let records: Vec<Value> = state
		.movies
		.iter()
		.filter(|record| {
			ids.is_empty()
				|| record["radarrId"]
					.as_i64()
					.is_some_and(|id| ids.contains(&id))
		})
		.cloned()
		.collect();
	let total = records.len();

	Json(json!({ "data": window(records, &params, 0), "total": total }))
}

async fn wanted_episodes(
	State(state): Shared,
	Query(params): Params,
	fault: Option<Extension<Fault>>,
) -> Json<Value> {
	let mut state = lock(&state);
	let moved = moved(&mut state.moved, fault);
	let records = newest_first(state.wanted_episodes.clone(), "sonarrEpisodeId");
	let total = records.len();

	Json(json!({ "data": window(records, &params, moved), "total": total }))
}

async fn wanted_movies(
	State(state): Shared,
	Query(params): Params,
	fault: Option<Extension<Fault>>,
) -> Json<Value> {
	let mut state = lock(&state);
	let moved = moved(&mut state.moved, fault);
	let records = newest_first(state.wanted_movies.clone(), "radarrId");
	let total = records.len();

	Json(json!({ "data": window(records, &params, moved), "total": total }))
}

/// One history. Like Bazarr, it counts every event as the total, whatever the filter, and takes
/// an id of 0 as no id.
fn history(all: &[Value], params: &[(String, String)], filter: &str, field: &str) -> Json<Value> {
	let only = numbers(params, filter)
		.first()
		.copied()
		.filter(|id| *id != 0);
	let records: Vec<Value> = all
		.iter()
		.filter(|record| only.is_none_or(|id| record[field].as_i64() == Some(id)))
		.cloned()
		.collect();

	Json(json!({ "data": window(records, params, 0), "total": all.len() }))
}

async fn episode_history(State(state): Shared, Query(params): Params) -> Json<Value> {
	history(
		&lock(&state).episode_history,
		&params,
		"episodeid",
		"sonarrEpisodeId",
	)
}

async fn movie_history(State(state): Shared, Query(params): Params) -> Json<Value> {
	history(&lock(&state).movie_history, &params, "radarrid", "radarrId")
}

/// The text of the parameter `name`, the first time it was given.
fn text<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
	params
		.iter()
		.find(|(key, _)| key == name)
		.map(|(_, value)| value.as_str())
}

/// What the real app's parser answers for a required parameter that is missing.
fn missing(name: &str) -> Response {
	(
		StatusCode::BAD_REQUEST,
		Json(
			json!({ "message": { name: "Missing required parameter in the JSON body or the \
			post body or the query string" } }),
		),
	)
		.into_response()
}

/// The parameters of a search after the ids: the language, and the two flags the real app
/// requires.
fn search_language(params: &[(String, String)]) -> Result<String, Response> {
	for name in ["forced", "hi"] {
		if text(params, name).is_none() {
			return Err(missing(name));
		}
	}

	text(params, "language")
		.map(str::to_owned)
		.ok_or_else(|| missing("language"))
}

/// `PATCH /api/episodes/subtitles`: a search for one language of one episode.
async fn search_episode(State(state): Shared, Query(params): Params) -> Response {
	let Some(&series_id) = numbers(&params, "seriesid").first() else {
		return missing("seriesid");
	};
	let Some(&episode_id) = numbers(&params, "episodeid").first() else {
		return missing("episodeid");
	};
	let language = match search_language(&params) {
		Ok(language) => language,
		Err(refusal) => return refusal,
	};
	let mut state = lock(&state);
	let Some(at) = state.episodes.iter().position(|record| {
		record["sonarrEpisodeId"] == json!(episode_id)
			&& record["sonarrSeriesId"] == json!(series_id)
	}) else {
		return (StatusCode::NOT_FOUND, "Episode not found").into_response();
	};

	if state.take_offer(Offer::Episode(episode_id), &language) {
		found(&mut state.episodes[at], &language);
		let lacked = state.episodes[at]["missing_subtitles"].clone();

		for wanted in &mut state.wanted_episodes {
			if wanted["sonarrEpisodeId"] == json!(episode_id) {
				wanted["missing_subtitles"] = lacked.clone();
			}
		}

		state.wanted_episodes.retain(|wanted| {
			wanted["missing_subtitles"]
				.as_array()
				.is_some_and(|lacked| !lacked.is_empty())
		});
	}

	StatusCode::NO_CONTENT.into_response()
}

/// `PATCH /api/movies/subtitles`: a search for one language of one movie.
async fn search_movie(State(state): Shared, Query(params): Params) -> Response {
	let Some(&radarr_id) = numbers(&params, "radarrid").first() else {
		return missing("radarrid");
	};
	let language = match search_language(&params) {
		Ok(language) => language,
		Err(refusal) => return refusal,
	};
	let mut state = lock(&state);
	let Some(at) = state
		.movies
		.iter()
		.position(|record| record["radarrId"] == json!(radarr_id))
	else {
		return (StatusCode::NOT_FOUND, "Movie not found").into_response();
	};

	if state.take_offer(Offer::Movie(radarr_id), &language) {
		found(&mut state.movies[at], &language);
		let lacked = state.movies[at]["missing_subtitles"].clone();

		for wanted in &mut state.wanted_movies {
			if wanted["radarrId"] == json!(radarr_id) {
				wanted["missing_subtitles"] = lacked.clone();
			}
		}

		state.wanted_movies.retain(|wanted| {
			wanted["missing_subtitles"]
				.as_array()
				.is_some_and(|lacked| !lacked.is_empty())
		});
	}

	StatusCode::NO_CONTENT.into_response()
}
