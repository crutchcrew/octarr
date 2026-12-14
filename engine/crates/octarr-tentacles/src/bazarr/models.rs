//! Bazarr's records, as far as octarr reads them.
//!
//! Checked against the response models and the handlers under `bazarr/api` in Bazarr's source
//! at the tag `v1.6.3`. The same fields are in the models of `v1.4.0` and `v1.5.2`, except the
//! two a subtitle gained with 1.6. A model holds the fields octarr needs to say which subtitles
//! a file has and which it lacks, and ignores the rest. Only the id of the episode or movie is
//! required: Bazarr writes null for whatever it does not know, booleans and numbers included,
//! and every such field reads as empty.
//!
//! Bazarr names its fields in two styles, so each model renames them one by one.

use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::http::{or_default, tolerant_enum};
use crate::time::Timestamp;

tolerant_enum! {
	/// How Sonarr numbers a series, as Bazarr copied it. `seriesType` in the API.
	pub enum SeriesType {
		/// Season and episode numbers.
		Standard => "standard",
		/// By air date.
		Daily => "daily",
		/// Absolute episode numbers.
		Anime => "anime",
	}
}

tolerant_enum! {
	/// What a history event did. `action` in the API, which is a number: the names are the
	/// ones of `HistoryAction` in Bazarr's own web interface.
	///
	/// A number this build does not know is kept as its digits.
	pub enum HistoryAction {
		/// A subtitle file was deleted.
		Deleted => "0",
		/// Bazarr found and downloaded a subtitle by itself.
		Downloaded => "1",
		/// A user picked a subtitle and Bazarr downloaded it.
		ManuallyDownloaded => "2",
		/// A better subtitle replaced the one that was there.
		Upgraded => "3",
		/// A user uploaded a subtitle file.
		Uploaded => "4",
		/// A subtitle was synchronised with the audio.
		Synced => "5",
		/// A subtitle was translated from another one.
		Translated => "6",
		/// A subtitle was taken out of the video file. Since 1.6.
		Extracted => "7",
	}
}

/// Reads a [`HistoryAction`], which Bazarr writes as a number.
fn action<'de, D: Deserializer<'de>>(deserializer: D) -> Result<HistoryAction, D::Error> {
	Ok(match Option::<Value>::deserialize(deserializer)? {
		Some(Value::Number(number)) => HistoryAction::from(number.to_string().as_str()),
		Some(Value::String(text)) => HistoryAction::from(text.as_str()),
		_ => HistoryAction::default(),
	})
}

/// Reads a time Bazarr writes as Unix seconds with a fraction, or `None` for anything else.
fn unix_seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Timestamp>, D::Error> {
	let seconds = Option::<Value>::deserialize(deserializer)?
		.as_ref()
		.and_then(Value::as_f64);

	Ok(seconds
		.and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
		.filter(|since_epoch| !since_epoch.is_zero())
		.and_then(|since_epoch| Timestamp::UNIX_EPOCH.checked_add(since_epoch).ok()))
}

/// What Bazarr wraps a single record in.
#[derive(Debug, Deserialize)]
pub(super) struct Wrapped<T> {
	pub data: T,
}

/// What Bazarr wraps a list in. `total` is there on the lists that can be paged.
#[derive(Debug, Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub(super) struct Listed<T> {
	#[serde(default = "Vec::new", deserialize_with = "or_default")]
	pub data: Vec<T>,
	#[serde(default, deserialize_with = "or_default")]
	pub total: u64,
}

/// What Bazarr says about itself. The `data` of `GET /api/system/status`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SystemStatus {
	/// Bazarr's version, such as `1.6.3`.
	pub bazarr_version: String,
	/// The version of the package it was installed from, with the packager's name.
	#[serde(default)]
	pub package_version: Option<String>,
	/// The version of the Sonarr it is connected to, as far as it knows.
	#[serde(default)]
	pub sonarr_version: Option<String>,
	/// The version of the Radarr it is connected to, as far as it knows.
	#[serde(default)]
	pub radarr_version: Option<String>,
	/// The operating system it runs on.
	#[serde(default)]
	pub operating_system: Option<String>,
	/// The version of Python it runs on.
	#[serde(default)]
	pub python_version: Option<String>,
	/// The database it keeps its data in, with its version.
	#[serde(default)]
	pub database_engine: Option<String>,
	/// When it started.
	#[serde(default, deserialize_with = "unix_seconds")]
	pub start_time: Option<Timestamp>,
	/// The name of the time zone it runs in. The times in its history are in this zone.
	#[serde(default)]
	pub timezone: Option<String>,
}

/// A subtitle language with its two flags: the kind of subtitle a file has, lacks or got.
/// `subtitles_language_model` in the API.
///
/// Bazarr treats a language with a flag as a language of its own: forced English is wanted, and
/// missing, apart from English.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct Language {
	/// The language's name in English.
	#[serde(default)]
	pub name: Option<String>,
	/// The two-letter code, such as `en`, or Bazarr's own for the few languages without one,
	/// such as `pb`. Empty when Bazarr sends none.
	#[serde(default, deserialize_with = "or_default")]
	pub code2: String,
	/// The three-letter code.
	#[serde(default)]
	pub code3: Option<String>,
	/// Only the lines for speech in another language than the audio.
	#[serde(default, deserialize_with = "or_default")]
	pub forced: bool,
	/// For the hearing impaired: with sounds and speaker names.
	#[serde(default, deserialize_with = "or_default")]
	pub hi: bool,
}

/// A language of a file's audio. `audio_language_model` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct AudioLanguage {
	/// The language's name in English.
	#[serde(default)]
	pub name: Option<String>,
	/// The two-letter code. Empty when Bazarr sends none.
	#[serde(default, deserialize_with = "or_default")]
	pub code2: String,
	/// The three-letter code.
	#[serde(default)]
	pub code3: Option<String>,
}

/// One subtitle a video file has: a file beside it, or a track inside it. `subtitles_model` in
/// the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Subtitle {
	/// The language's name in English.
	#[serde(default)]
	pub name: Option<String>,
	/// The two-letter code. Empty when Bazarr sends none.
	#[serde(default, deserialize_with = "or_default")]
	pub code2: String,
	/// The three-letter code.
	#[serde(default)]
	pub code3: Option<String>,
	/// Where the subtitle file is, as Bazarr sees it after its path mappings. `None` for a track
	/// inside the video file.
	#[serde(default)]
	pub path: Option<String>,
	/// Only the lines for speech in another language than the audio.
	#[serde(default, deserialize_with = "or_default")]
	pub forced: bool,
	/// For the hearing impaired.
	#[serde(default, deserialize_with = "or_default")]
	pub hi: bool,
	/// The size of the subtitle file in bytes. 0 for a track inside the video file.
	#[serde(default, deserialize_with = "or_default")]
	pub file_size: i64,
	/// The number of the track inside the video file. Since 1.6.
	#[serde(default)]
	pub embedded_track_id: Option<i64>,
	/// Bazarr's id of the subtitle. Since 1.6.
	#[serde(default)]
	pub id: Option<i64>,
}

impl Subtitle {
	/// Whether the subtitle is a track inside the video file and not a file beside it.
	#[must_use]
	pub const fn is_embedded(&self) -> bool {
		self.path.is_none()
	}
}

/// One episode with the subtitles its file has and lacks. `EpisodeGetResponse` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Episode {
	/// Sonarr's id of the episode, which is also Bazarr's.
	#[serde(rename = "sonarrEpisodeId")]
	pub sonarr_episode_id: i64,
	/// Sonarr's id of the series.
	#[serde(default, rename = "sonarrSeriesId", deserialize_with = "or_default")]
	pub sonarr_series_id: i64,
	/// The season's number.
	#[serde(default, deserialize_with = "or_default")]
	pub season: i64,
	/// The episode's number in the season.
	#[serde(default, deserialize_with = "or_default")]
	pub episode: i64,
	/// The episode's title.
	#[serde(default)]
	pub title: Option<String>,
	/// Whether Bazarr looks for subtitles for it.
	#[serde(default, deserialize_with = "or_default")]
	pub monitored: bool,
	/// Where the video file is, as Bazarr sees it after its path mappings.
	#[serde(default)]
	pub path: Option<String>,
	/// The release name the file was imported from.
	#[serde(default, rename = "sceneName")]
	pub scene_name: Option<String>,
	/// The languages of the file's audio.
	#[serde(default, deserialize_with = "or_default")]
	pub audio_language: Vec<AudioLanguage>,
	/// The subtitles the file has.
	#[serde(default, deserialize_with = "or_default")]
	pub subtitles: Vec<Subtitle>,
	/// The subtitles its languages profile asks for and it lacks.
	#[serde(default, deserialize_with = "or_default")]
	pub missing_subtitles: Vec<Language>,
}

/// One movie with the subtitles its file has and lacks. `movies_data_model` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Movie {
	/// Radarr's id of the movie, which is also Bazarr's.
	#[serde(rename = "radarrId")]
	pub radarr_id: i64,
	/// The movie's title.
	#[serde(default)]
	pub title: Option<String>,
	/// The year it came out, as text.
	#[serde(default)]
	pub year: Option<String>,
	/// Its id at `IMDb`.
	#[serde(default, rename = "imdbId")]
	pub imdb_id: Option<String>,
	/// Whether Bazarr looks for subtitles for it.
	#[serde(default, deserialize_with = "or_default")]
	pub monitored: bool,
	/// Where the video file is, as Bazarr sees it after its path mappings.
	#[serde(default)]
	pub path: Option<String>,
	/// The release name the file was imported from.
	#[serde(default, rename = "sceneName")]
	pub scene_name: Option<String>,
	/// The languages profile that says which subtitles it should have. `None` without one:
	/// Bazarr then wants no subtitle for it.
	#[serde(default, rename = "profileId")]
	pub profile_id: Option<i64>,
	/// The names of its tags in Radarr.
	#[serde(default, deserialize_with = "or_default")]
	pub tags: Vec<String>,
	/// The languages of the file's audio.
	#[serde(default, deserialize_with = "or_default")]
	pub audio_language: Vec<AudioLanguage>,
	/// The subtitles the file has.
	#[serde(default, deserialize_with = "or_default")]
	pub subtitles: Vec<Subtitle>,
	/// The subtitles its languages profile asks for and it lacks.
	#[serde(default, deserialize_with = "or_default")]
	pub missing_subtitles: Vec<Language>,
}

/// One episode that lacks subtitles. `wanted_episodes_data_model` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WantedEpisode {
	/// Sonarr's id of the episode.
	#[serde(rename = "sonarrEpisodeId")]
	pub sonarr_episode_id: i64,
	/// Sonarr's id of the series.
	#[serde(default, rename = "sonarrSeriesId", deserialize_with = "or_default")]
	pub sonarr_series_id: i64,
	/// The series' title.
	#[serde(default, rename = "seriesTitle")]
	pub series_title: Option<String>,
	/// The season and the episode as Bazarr writes them together: `2x5`.
	#[serde(default)]
	pub episode_number: Option<String>,
	/// The episode's title.
	#[serde(default, rename = "episodeTitle")]
	pub episode_title: Option<String>,
	/// The subtitles it lacks.
	#[serde(default, deserialize_with = "or_default")]
	pub missing_subtitles: Vec<Language>,
	/// The release name the file was imported from.
	#[serde(default, rename = "sceneName")]
	pub scene_name: Option<String>,
	/// The names of the series' tags in Sonarr.
	#[serde(default, deserialize_with = "or_default")]
	pub tags: Vec<String>,
	/// How Sonarr numbers the series.
	#[serde(default, rename = "seriesType")]
	pub series_type: SeriesType,
}

/// One movie that lacks subtitles. `wanted_movies_data_model` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct WantedMovie {
	/// Radarr's id of the movie.
	#[serde(rename = "radarrId")]
	pub radarr_id: i64,
	/// The movie's title.
	#[serde(default)]
	pub title: Option<String>,
	/// The subtitles it lacks.
	#[serde(default, deserialize_with = "or_default")]
	pub missing_subtitles: Vec<Language>,
	/// The release name the file was imported from.
	#[serde(default, rename = "sceneName")]
	pub scene_name: Option<String>,
	/// The names of its tags in Radarr.
	#[serde(default, deserialize_with = "or_default")]
	pub tags: Vec<String>,
}

/// One thing Bazarr did to the subtitles of an episode. `history_episodes_data_model` in the
/// API.
///
/// The API gives an event no id, so the episode's id is the one field it must have. It gives
/// no time a program can use either: see [`EpisodeHistoryEvent::at`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct EpisodeHistoryEvent {
	/// Sonarr's id of the episode.
	#[serde(rename = "sonarrEpisodeId")]
	pub sonarr_episode_id: i64,
	/// Sonarr's id of the series.
	#[serde(default, rename = "sonarrSeriesId", deserialize_with = "or_default")]
	pub sonarr_series_id: i64,
	/// What Bazarr did.
	#[serde(default, deserialize_with = "action")]
	pub action: HistoryAction,
	/// The series' title.
	#[serde(default, rename = "seriesTitle")]
	pub series_title: Option<String>,
	/// The season and the episode as Bazarr writes them together: `2x5`.
	#[serde(default)]
	pub episode_number: Option<String>,
	/// The episode's title.
	#[serde(default, rename = "episodeTitle")]
	pub episode_title: Option<String>,
	/// The language of the subtitle. Bazarr writes an event without one as a language of nulls,
	/// which reads as a language with an empty code.
	#[serde(default)]
	pub language: Option<Language>,
	/// The provider the subtitle came from.
	#[serde(default)]
	pub provider: Option<String>,
	/// How well the subtitle matched the file, as Bazarr writes it: `95.83%`.
	#[serde(default)]
	pub score: Option<String>,
	/// Where the subtitle file is, as Bazarr sees it after its path mappings.
	#[serde(default)]
	pub subtitles_path: Option<String>,
	/// What happened, in words.
	#[serde(default)]
	pub description: Option<String>,
	/// When it happened, in Bazarr's own time zone and in the date format of its locale, such
	/// as `01/31/30 13:45:00`. `parsed_timestamp` in the API. It has no offset and its format
	/// depends on the host, so octarr shows it and does not compute with it.
	#[serde(default, rename = "parsed_timestamp")]
	pub at: Option<String>,
	/// How long ago it happened, in words: `3 hours ago`. `timestamp` in the API.
	#[serde(default, rename = "timestamp")]
	pub ago: Option<String>,
	/// Whether Bazarr could still replace the subtitle with a better one.
	#[serde(default, deserialize_with = "or_default")]
	pub upgradable: bool,
	/// Whether the subtitle is on Bazarr's blacklist.
	#[serde(default, deserialize_with = "or_default")]
	pub blacklisted: bool,
	/// What of the release the subtitle matched.
	#[serde(default, deserialize_with = "or_default")]
	pub matches: Vec<String>,
	/// What of the release the subtitle did not match.
	#[serde(default, deserialize_with = "or_default")]
	pub dont_matches: Vec<String>,
}

/// One thing Bazarr did to the subtitles of a movie. `history_movies_data_model` in the API.
///
/// Like [`EpisodeHistoryEvent`], it has no id of its own and no time a program can use.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct MovieHistoryEvent {
	/// Radarr's id of the movie.
	#[serde(rename = "radarrId")]
	pub radarr_id: i64,
	/// What Bazarr did.
	#[serde(default, deserialize_with = "action")]
	pub action: HistoryAction,
	/// The movie's title.
	#[serde(default)]
	pub title: Option<String>,
	/// The language of the subtitle.
	#[serde(default)]
	pub language: Option<Language>,
	/// The provider the subtitle came from.
	#[serde(default)]
	pub provider: Option<String>,
	/// How well the subtitle matched the file, as Bazarr writes it: `95.83%`.
	#[serde(default)]
	pub score: Option<String>,
	/// Where the subtitle file is, as Bazarr sees it after its path mappings.
	#[serde(default)]
	pub subtitles_path: Option<String>,
	/// What happened, in words.
	#[serde(default)]
	pub description: Option<String>,
	/// When it happened, in Bazarr's own time zone and locale. See [`EpisodeHistoryEvent::at`].
	#[serde(default, rename = "parsed_timestamp")]
	pub at: Option<String>,
	/// How long ago it happened, in words. `timestamp` in the API.
	#[serde(default, rename = "timestamp")]
	pub ago: Option<String>,
	/// Whether Bazarr could still replace the subtitle with a better one.
	#[serde(default, deserialize_with = "or_default")]
	pub upgradable: bool,
	/// Whether the subtitle is on Bazarr's blacklist.
	#[serde(default, deserialize_with = "or_default")]
	pub blacklisted: bool,
	/// What of the release the subtitle matched.
	#[serde(default, deserialize_with = "or_default")]
	pub matches: Vec<String>,
	/// What of the release the subtitle did not match.
	#[serde(default, deserialize_with = "or_default")]
	pub dont_matches: Vec<String>,
}
