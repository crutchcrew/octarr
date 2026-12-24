//! Jellyfin's records, as far as octarr reads them.
//!
//! Checked against the model classes and the controllers in Jellyfin's source
//! (`jellyfin/jellyfin`) at the tag `v12.4`. Jellyfin writes its fields in Pascal case, its
//! enums as their names, an id as 32 hex digits, and leaves a field that is null out of the
//! answer.
//!
//! Only an id is required of a record: any other field that is missing or null reads as empty,
//! so one odd record does not fail a whole list. A virtual folder is named, not numbered, so its
//! name is what it must have.
//!
//! [`LibraryOptions`] and [`UserConfiguration`] are the two objects Jellyfin takes back whole
//! when one is changed. They keep what they were not written to read: see [`LibraryOptions`].

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::http::{or_default, tolerant_enum};
use crate::time::{Timestamp, lenient};

/// How many of Jellyfin's ticks make a second: a tick is 100 nanoseconds.
const NANOSECONDS_PER_TICK: u64 = 100;

tolerant_enum! {
	/// What a library holds. `CollectionTypeOptions` in the source. A library of mixed content
	/// has none and reads as the default, `Unknown("")`.
	pub enum CollectionType {
		/// Movies.
		Movies => "movies",
		/// Shows.
		TvShows => "tvshows",
		/// Music.
		Music => "music",
		/// Music videos.
		MusicVideos => "musicvideos",
		/// Home videos and photos.
		HomeVideos => "homevideos",
		/// Collections of movies.
		BoxSets => "boxsets",
		/// Books.
		Books => "books",
		/// Movies and shows together.
		Mixed => "mixed",
	}
}

tolerant_enum! {
	/// Whether a library is being refreshed. The three words `GetVirtualFolders` writes in the
	/// source.
	pub enum RefreshStatus {
		/// A refresh runs.
		Active => "Active",
		/// A refresh waits its turn.
		Queued => "Queued",
		/// Nothing runs or waits.
		Idle => "Idle",
	}
}

tolerant_enum! {
	/// Which embedded subtitles a library lets a player use. `EmbeddedSubtitleOptions` in the
	/// source.
	pub enum EmbeddedSubtitles {
		/// All of them.
		AllowAll => "AllowAll",
		/// Only those that are text.
		AllowText => "AllowText",
		/// Only those that are images.
		AllowImage => "AllowImage",
		/// None.
		AllowNone => "AllowNone",
	}
}

tolerant_enum! {
	/// When a user is shown subtitles. `SubtitlePlaybackMode` in the source.
	pub enum SubtitleMode {
		/// When the audio is not in the user's language.
		Default => "Default",
		/// Always.
		Always => "Always",
		/// Only the forced ones.
		OnlyForced => "OnlyForced",
		/// Never.
		None => "None",
		/// When the audio is not in the user's language, or the subtitles match it.
		Smart => "Smart",
	}
}

tolerant_enum! {
	/// What a stream of a file carries. `MediaStreamType` in the source.
	pub enum StreamKind {
		/// Sound.
		Audio => "Audio",
		/// Picture.
		Video => "Video",
		/// Subtitles.
		Subtitle => "Subtitle",
		/// A cover or another image inside the file.
		EmbeddedImage => "EmbeddedImage",
		/// Anything else, such as chapters or fonts.
		Data => "Data",
		/// Lyrics.
		Lyric => "Lyric",
	}
}

tolerant_enum! {
	/// Where an item is. `LocationType` in the source.
	pub enum LocationType {
		/// A file or a folder on disk.
		FileSystem => "FileSystem",
		/// Somewhere else, reached by a URL.
		Remote => "Remote",
		/// Nowhere: a placeholder, such as an episode that has aired and has no file.
		Virtual => "Virtual",
		/// On a disk that is not there now.
		Offline => "Offline",
	}
}

tolerant_enum! {
	/// The kind of an item. `BaseItemKind` in the source, whole, because it is also what a
	/// caller asks for items by.
	pub enum ItemKind {
		/// The root of every library.
		AggregateFolder => "AggregateFolder",
		/// A song.
		Audio => "Audio",
		/// An audio book.
		AudioBook => "AudioBook",
		/// A folder a plugin provides.
		BasePluginFolder => "BasePluginFolder",
		/// A book.
		Book => "Book",
		/// A collection of movies.
		BoxSet => "BoxSet",
		/// A channel a plugin provides.
		Channel => "Channel",
		/// A folder inside such a channel.
		ChannelFolderItem => "ChannelFolderItem",
		/// A library.
		CollectionFolder => "CollectionFolder",
		/// An episode of a show.
		Episode => "Episode",
		/// A plain folder.
		Folder => "Folder",
		/// A genre.
		Genre => "Genre",
		/// The folder of the playlists users made.
		ManualPlaylistsFolder => "ManualPlaylistsFolder",
		/// A movie.
		Movie => "Movie",
		/// A live TV channel.
		LiveTvChannel => "LiveTvChannel",
		/// A live TV program.
		LiveTvProgram => "LiveTvProgram",
		/// A music album.
		MusicAlbum => "MusicAlbum",
		/// A music artist.
		MusicArtist => "MusicArtist",
		/// A music genre.
		MusicGenre => "MusicGenre",
		/// A music video.
		MusicVideo => "MusicVideo",
		/// A person, such as an actor.
		Person => "Person",
		/// A photo.
		Photo => "Photo",
		/// A photo album.
		PhotoAlbum => "PhotoAlbum",
		/// A playlist.
		Playlist => "Playlist",
		/// The folder of the playlists.
		PlaylistsFolder => "PlaylistsFolder",
		/// A program of a TV guide.
		Program => "Program",
		/// A recording.
		Recording => "Recording",
		/// A season of a show.
		Season => "Season",
		/// A show.
		Series => "Series",
		/// A studio.
		Studio => "Studio",
		/// A trailer.
		Trailer => "Trailer",
		/// A TV channel.
		TvChannel => "TvChannel",
		/// A TV program.
		TvProgram => "TvProgram",
		/// The root of a user's libraries.
		UserRootFolder => "UserRootFolder",
		/// A user's view of a library.
		UserView => "UserView",
		/// A video that is neither a movie nor an episode.
		Video => "Video",
		/// A year.
		Year => "Year",
	}
}

/// What Jellyfin says about itself. `SystemInfo` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct SystemInfo {
	/// Jellyfin's version, such as `12.4.0`.
	#[serde(default, deserialize_with = "or_default")]
	pub version: String,
	/// What the server calls its product: `Jellyfin Server`.
	#[serde(default)]
	pub product_name: Option<String>,
	/// The name the user gave this server.
	#[serde(default)]
	pub server_name: Option<String>,
	/// The server's own id.
	#[serde(default)]
	pub id: Option<String>,
	/// Whether its first-run setup is done.
	#[serde(default)]
	pub startup_wizard_completed: Option<bool>,
	/// Whether a change waits for a restart.
	#[serde(default)]
	pub has_pending_restart: bool,
	/// Whether it is shutting down.
	#[serde(default)]
	pub is_shutting_down: bool,
}

/// One folder of a library. `MediaPathInfo` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct MediaPath {
	/// The folder, as Jellyfin sees it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub path: Option<String>,
	/// Every field this build does not read, kept as Jellyfin sent it.
	#[serde(flatten)]
	pub other: Map<String, Value>,
}

/// The settings of one library. `LibraryOptions` in the source.
///
/// Jellyfin takes this object back whole: a write that left a field out would set that field to
/// its default. So the object keeps everything it was sent. A field this build reads is here by
/// name, and every other field is in [`LibraryOptions::other`], untouched. Each named field is
/// an `Option` that is not written when it is `None`, because Jellyfin leaves a null field out
/// and a field it never sent must not be written back as `false` or as empty. Written again, the
/// object is the one that was read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct LibraryOptions {
	/// Whether the library is used at all.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub enabled: Option<bool>,
	/// Whether Jellyfin watches the folders and picks up a new file without a scan.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub enable_realtime_monitor: Option<bool>,
	/// The folders of the library.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub path_infos: Option<Vec<MediaPath>>,
	/// Whether metadata is saved beside the media.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub save_local_metadata: Option<bool>,
	/// The language metadata is fetched in. `None` follows the server's.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub preferred_metadata_language: Option<String>,
	/// The country metadata is fetched for. `None` follows the server's.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub metadata_country_code: Option<String>,
	/// After how many days metadata is refreshed by itself. 0 is never.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub automatic_refresh_interval_days: Option<i64>,
	/// The languages subtitles are downloaded in.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub subtitle_download_languages: Option<Vec<String>>,
	/// Whether no subtitle is downloaded for a file that has one inside.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub skip_subtitles_if_embedded_subtitles_present: Option<bool>,
	/// Whether no subtitle is downloaded when the audio is in the language already.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub skip_subtitles_if_audio_track_matches: Option<bool>,
	/// Whether a downloaded subtitle must match the file exactly.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub require_perfect_subtitle_match: Option<bool>,
	/// Whether a downloaded subtitle is saved beside the media.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub save_subtitles_with_media: Option<bool>,
	/// Which embedded subtitles a player may use.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub allow_embedded_subtitles: Option<EmbeddedSubtitles>,
	/// Every field this build does not read, kept as Jellyfin sent it.
	#[serde(flatten)]
	pub other: Map<String, Value>,
}

/// One library. `VirtualFolderInfo` in the source.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct VirtualFolder {
	/// The library's name, which is also the name of its folder in Jellyfin's data. No two
	/// libraries share one.
	pub name: String,
	/// The id of the library's item: what [`Jellyfin::items`](super::Jellyfin::items) takes.
	/// `None` for a library Jellyfin has not scanned yet.
	#[serde(default)]
	pub item_id: Option<String>,
	/// The folders it reads, as Jellyfin sees them.
	#[serde(default, deserialize_with = "or_default")]
	pub locations: Vec<String>,
	/// What it holds.
	#[serde(default)]
	pub collection_type: CollectionType,
	/// Its settings. `None` for a library Jellyfin has not scanned yet.
	#[serde(default)]
	pub library_options: Option<LibraryOptions>,
	/// Whether it is being refreshed.
	#[serde(default)]
	pub refresh_status: RefreshStatus,
	/// How far a running refresh is, in percent.
	#[serde(default)]
	pub refresh_progress: Option<f64>,
}

/// What a user set for playback. `UserConfiguration` in the source.
///
/// Jellyfin takes this object back whole, so it keeps everything it was sent, in the way
/// [`LibraryOptions`] does.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct UserConfiguration {
	/// The language the user wants to hear, as a three-letter code. `None` follows the file.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub audio_language_preference: Option<String>,
	/// Whether the file's default audio track plays, whatever its language.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub play_default_audio_track: Option<bool>,
	/// The language the user wants subtitles in, as a three-letter code.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub subtitle_language_preference: Option<String>,
	/// When the user is shown subtitles.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub subtitle_mode: Option<SubtitleMode>,
	/// Whether the audio track the user last picked for a show is picked again.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub remember_audio_selections: Option<bool>,
	/// Whether the subtitle the user last picked for a show is picked again.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub remember_subtitle_selections: Option<bool>,
	/// Every field this build does not read, kept as Jellyfin sent it.
	#[serde(flatten)]
	pub other: Map<String, Value>,
}

/// What a user may do, as far as it says whose settings count. `UserPolicy` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct UserPolicy {
	/// Whether the user administers the server.
	#[serde(default)]
	pub is_administrator: bool,
	/// Whether the user is barred from signing in.
	#[serde(default)]
	pub is_disabled: bool,
	/// Whether the user is left off the sign-in screen.
	#[serde(default)]
	pub is_hidden: bool,
}

/// One user. `UserDto` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct User {
	/// Jellyfin's id of the user.
	pub id: String,
	/// The user's name.
	#[serde(default)]
	pub name: Option<String>,
	/// What the user set for playback.
	#[serde(default)]
	pub configuration: Option<UserConfiguration>,
	/// What the user may do.
	#[serde(default)]
	pub policy: Option<UserPolicy>,
	/// When the user last signed in.
	#[serde(default, deserialize_with = "lenient")]
	pub last_login_date: Option<Timestamp>,
	/// When the user last did anything.
	#[serde(default, deserialize_with = "lenient")]
	pub last_activity_date: Option<Timestamp>,
}

/// One stream of a file. `MediaStream` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one of the stream's own flags, read as Jellyfin writes it"
)]
pub struct MediaStream {
	/// Its place among the file's streams.
	#[serde(default, deserialize_with = "or_default")]
	pub index: i64,
	/// What it carries. `Type` in the API.
	#[serde(default, rename = "Type")]
	pub kind: StreamKind,
	/// Its codec, such as `hevc`, `eac3` or `subrip`.
	#[serde(default)]
	pub codec: Option<String>,
	/// Its language, as the file says it: most often a three-letter code. `None` when the file
	/// does not say.
	#[serde(default)]
	pub language: Option<String>,
	/// The title the file gives it.
	#[serde(default)]
	pub title: Option<String>,
	/// Whether the file marks it as the one to play by default.
	#[serde(default)]
	pub is_default: bool,
	/// Whether the file marks it as forced: subtitles for the parts in another language.
	#[serde(default)]
	pub is_forced: bool,
	/// Whether it is for the hard of hearing.
	#[serde(default)]
	pub is_hearing_impaired: bool,
	/// Whether it is a file of its own beside the media, such as a subtitle file.
	#[serde(default)]
	pub is_external: bool,
	/// The file of a stream that is one of its own.
	#[serde(default)]
	pub path: Option<String>,
	/// How many audio channels.
	#[serde(default)]
	pub channels: Option<i64>,
	/// Bits per second.
	#[serde(default)]
	pub bit_rate: Option<i64>,
	/// The picture's width.
	#[serde(default)]
	pub width: Option<i64>,
	/// The picture's height.
	#[serde(default)]
	pub height: Option<i64>,
}

/// One item of a library: a movie, a show, a season, an episode. `BaseItemDto` in the source,
/// as far as it says which file an item is and what is in it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Item {
	/// Jellyfin's id of the item: 32 hex digits.
	pub id: String,
	/// Its name.
	#[serde(default)]
	pub name: Option<String>,
	/// What kind of item it is. `Type` in the API.
	#[serde(default, rename = "Type")]
	pub kind: ItemKind,
	/// Where it is, which tells a file from a placeholder.
	#[serde(default)]
	pub location_type: LocationType,
	/// Its file or folder, as Jellyfin sees it. `None` for a placeholder.
	#[serde(default)]
	pub path: Option<String>,
	/// The file's container, such as `mkv`.
	#[serde(default)]
	pub container: Option<String>,
	/// Its ids at the metadata providers, by the provider's name: `Tmdb`, `Imdb`, `Tvdb`. Read
	/// one with [`Item::provider_id`], which does not mind the case.
	#[serde(default, deserialize_with = "present")]
	pub provider_ids: BTreeMap<String, String>,
	/// The streams of its file. Empty for anything that is not a file.
	#[serde(default, deserialize_with = "or_default")]
	pub media_streams: Vec<MediaStream>,
	/// Its running time in ticks of 100 nanoseconds. [`Item::run_time`] gives a duration.
	#[serde(default)]
	pub run_time_ticks: Option<i64>,
	/// When Jellyfin first saw it: for a file, most often the file's own date.
	#[serde(default, deserialize_with = "lenient")]
	pub date_created: Option<Timestamp>,
	/// When it was first shown.
	#[serde(default, deserialize_with = "lenient")]
	pub premiere_date: Option<Timestamp>,
	/// The year it is from.
	#[serde(default)]
	pub production_year: Option<i64>,
	/// The id of the item it is shown under: a season for an episode, a show for a season.
	#[serde(default)]
	pub parent_id: Option<String>,
	/// The id of its show, for a season or an episode.
	#[serde(default)]
	pub series_id: Option<String>,
	/// The name of its show.
	#[serde(default)]
	pub series_name: Option<String>,
	/// The id of its season, for an episode.
	#[serde(default)]
	pub season_id: Option<String>,
	/// The number of an episode in its season, or of a season in its show.
	#[serde(default)]
	pub index_number: Option<i64>,
	/// The last episode's number, for a file that holds more than one.
	#[serde(default)]
	pub index_number_end: Option<i64>,
	/// The season's number, for an episode.
	#[serde(default)]
	pub parent_index_number: Option<i64>,
	/// The tag of each image it has, by the image's type, such as `Primary`. `ImageTags` in the
	/// API. Empty when it has none, or when the read did not ask for images.
	#[serde(default, deserialize_with = "present")]
	pub image_tags: BTreeMap<String, String>,
}

impl Item {
	/// Its id at `provider`, such as `tmdb`, in any case.
	#[must_use]
	pub fn provider_id(&self, provider: &str) -> Option<&str> {
		self.provider_ids
			.iter()
			.find(|(name, _)| name.eq_ignore_ascii_case(provider))
			.map(|(_, id)| id.as_str())
	}

	/// Whether it has a primary image: the poster of a movie or a show, the still of an episode.
	#[must_use]
	pub fn has_primary_image(&self) -> bool {
		has_primary(&self.image_tags)
	}

	/// Its running time.
	#[must_use]
	pub fn run_time(&self) -> Option<Duration> {
		let ticks = u64::try_from(self.run_time_ticks?).ok()?;

		ticks
			.checked_mul(NANOSECONDS_PER_TICK)
			.map(Duration::from_nanos)
	}
}

/// One airing of a programme in the live TV guide. `BaseItemDto` in the source, as far as it says
/// which episode is on and whether the guide has a picture of it.
///
/// Its [`Programme::name`] is the show's name, and its numbers are the guide's: a guide that gives
/// none leaves them out.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Programme {
	/// Jellyfin's id of the airing: 32 hex digits. The same episode at another time has another.
	pub id: String,
	/// The name of the show, or of the film.
	#[serde(default)]
	pub name: Option<String>,
	/// The episode's title.
	#[serde(default)]
	pub episode_title: Option<String>,
	/// The number of the episode in its season.
	#[serde(default)]
	pub index_number: Option<i64>,
	/// The season's number.
	#[serde(default)]
	pub parent_index_number: Option<i64>,
	/// The tag of each image it has, by the image's type. `ImageTags` in the API.
	#[serde(default, deserialize_with = "present")]
	pub image_tags: BTreeMap<String, String>,
}

impl Programme {
	/// Whether the guide has a picture of it.
	#[must_use]
	pub fn has_primary_image(&self) -> bool {
		has_primary(&self.image_tags)
	}
}

/// Whether `tags`, an item's `ImageTags`, name a primary image.
fn has_primary(tags: &BTreeMap<String, String>) -> bool {
	tags.iter()
		.any(|(kind, tag)| kind.eq_ignore_ascii_case("Primary") && !tag.is_empty())
}

/// Reads a map of names to texts and drops the entries without a text. Jellyfin leaves a null
/// field out, but not a null inside a map.
fn present<'de, D: Deserializer<'de>>(
	deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
	let raw = Option::<BTreeMap<String, Option<String>>>::deserialize(deserializer)?;

	Ok(raw
		.unwrap_or_default()
		.into_iter()
		.filter_map(|(name, text)| Some((name, text?)))
		.collect())
}

/// One page of items. `QueryResult` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase", bound(deserialize = "T: Deserialize<'de>"))]
pub(super) struct ItemsPage<T = Item> {
	/// `None` when the server sends no count. That is not a library of nothing.
	#[serde(default)]
	pub total_record_count: Option<u64>,
	#[serde(default, deserialize_with = "or_default")]
	pub items: Vec<T>,
}
