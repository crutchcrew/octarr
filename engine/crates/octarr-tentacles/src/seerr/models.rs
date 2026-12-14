//! Seerr's records, as far as octarr reads them.
//!
//! Checked against the entities, the settings types and the routes in Seerr's source
//! (`seerr-team/seerr`) at the tag `v3.5.2`, and against its `OpenAPI` file, `seerr-api.yml`, at
//! the same tag. Where the two differ the source is followed: the file still lists six media
//! statuses, and the source has seven.
//!
//! Seerr writes its statuses as numbers, so they are declared with `numbered_enum!`, which is
//! [`tolerant_enum!`] for numbers: a number that is not listed is kept, never an error. Only an id
//! is required of a record: any other field that is missing or null reads as empty, so one odd
//! record does not fail a whole list.
//!
//! A model holds what the healer asks about and ignores the rest. Two things are left out on
//! purpose: the API key of each Sonarr and Radarr server, which the settings answer with, and a
//! user's e-mail address.

use serde::{Deserialize, Serialize};

use crate::http::{or_default, tolerant_enum};
use crate::time::{Timestamp, lenient};

/// Declares an enum whose values come from Seerr as numbers.
///
/// A number that is not listed becomes `Unknown` holding it as text, never an error. So does
/// anything else that stands where the number should be, and a null or a missing field is
/// `Unknown("")`. A listed number that arrives as text, `"2"`, is read as the number.
macro_rules! numbered_enum {
	(
		$(#[$meta:meta])*
		$vis:vis enum $name:ident {
			$( $(#[$variant_meta:meta])* $variant:ident => $number:literal ),+ $(,)?
		}
	) => {
		$(#[$meta])*
		#[derive(Debug, Clone, PartialEq, Eq, Hash)]
		$vis enum $name {
			$( $(#[$variant_meta])* $variant, )+
			/// A value this build does not know, as the app wrote it.
			Unknown(String),
		}

		impl $name {
			/// The value as the app numbers it. `None` for a value that is not a number.
			#[must_use]
			pub fn number(&self) -> Option<i64> {
				match self {
					$( Self::$variant => Some($number), )+
					Self::Unknown(raw) => raw.parse().ok(),
				}
			}
		}

		impl Default for $name {
			fn default() -> Self {
				Self::Unknown(String::new())
			}
		}

		impl From<i64> for $name {
			fn from(number: i64) -> Self {
				match number {
					$( $number => Self::$variant, )+
					_ => Self::Unknown(number.to_string()),
				}
			}
		}

		impl ::serde::Serialize for $name {
			fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
				match (self.number(), self) {
					(Some(number), _) => serializer.serialize_i64(number),
					(None, Self::Unknown(raw)) if !raw.is_empty() => serializer.serialize_str(raw),
					(None, _) => serializer.serialize_unit(),
				}
			}
		}

		impl<'de> ::serde::Deserialize<'de> for $name {
			fn deserialize<D: ::serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
				struct Visitor;

				impl ::serde::de::Visitor<'_> for Visitor {
					type Value = $name;

					fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
						f.write_str("a number")
					}

					fn visit_i64<E>(self, raw: i64) -> Result<$name, E> {
						Ok($name::from(raw))
					}

					fn visit_u64<E>(self, raw: u64) -> Result<$name, E> {
						Ok(i64::try_from(raw)
							.map_or_else(|_| $name::Unknown(raw.to_string()), <$name>::from))
					}

					fn visit_f64<E>(self, raw: f64) -> Result<$name, E> {
						Ok($name::Unknown(raw.to_string()))
					}

					fn visit_bool<E>(self, raw: bool) -> Result<$name, E> {
						Ok($name::Unknown(raw.to_string()))
					}

					fn visit_str<E>(self, raw: &str) -> Result<$name, E> {
						Ok(raw
							.parse::<i64>()
							.map_or_else(|_| $name::Unknown(raw.to_owned()), <$name>::from))
					}

					fn visit_unit<E>(self) -> Result<$name, E> {
						Ok($name::default())
					}
				}

				deserializer.deserialize_any(Visitor)
			}
		}
	};
}

numbered_enum! {
	/// Where a request stands. `MediaRequestStatus` in the source.
	pub enum RequestStatus {
		/// Waiting for an approval.
		Pending => 1,
		/// Approved, and handed to Sonarr or Radarr.
		Approved => 2,
		/// Declined.
		Declined => 3,
		/// Sonarr or Radarr did not take it.
		Failed => 4,
		/// What was asked for is available.
		Completed => 5,
	}
}

numbered_enum! {
	/// What Seerr knows of a title, or of one season, in one resolution. `MediaStatus` in the
	/// source.
	///
	/// The source's own `UNKNOWN`, 1, has no variant, as with every tolerant enum: it reads as
	/// `Unknown("1")`. It means that Seerr has a row for the title and neither a request nor a
	/// file behind it.
	pub enum MediaStatus {
		/// Requested, and the request waits for an approval.
		Pending => 2,
		/// Requested and approved: Sonarr or Radarr has it and no file has shown yet.
		Processing => 3,
		/// Some of it is in the library.
		PartiallyAvailable => 4,
		/// It is in the library.
		Available => 5,
		/// A user barred it from being requested.
		Blocklisted => 6,
		/// It was in the library and is gone.
		Deleted => 7,
	}
}

numbered_enum! {
	/// What an issue is about. `IssueType` in the source.
	pub enum IssueType {
		/// The picture.
		Video => 1,
		/// The sound.
		Audio => 2,
		/// The subtitles.
		Subtitles => 3,
		/// Anything else.
		Other => 4,
	}
}

numbered_enum! {
	/// Where an issue stands. `IssueStatus` in the source.
	pub enum IssueStatus {
		/// Reported and not dealt with.
		Open => 1,
		/// Dealt with.
		Resolved => 2,
	}
}

tolerant_enum! {
	/// A movie or a show. `MediaType` in the source.
	pub enum MediaType {
		/// A movie.
		Movie => "movie",
		/// A show.
		Tv => "tv",
	}
}

tolerant_enum! {
	/// The kind of series Seerr tells Sonarr a show is. The values of `seriesType` in the
	/// source's `SonarrSettings`.
	pub enum SeriesType {
		/// Seasons and episodes.
		Standard => "standard",
		/// One episode a day, named by its date.
		Daily => "daily",
		/// Absolute episode numbers.
		Anime => "anime",
	}
}

tolerant_enum! {
	/// Whether Sonarr is told to monitor the seasons that come later. The values of
	/// `monitorNewItems` in the source's `SonarrSettings`.
	pub enum MonitorNewItems {
		/// Every new season.
		All => "all",
		/// None of them.
		None => "none",
	}
}

/// What Seerr says about itself. The answer of `/status` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
	/// Seerr's version, such as `3.5.2`. A build from the development branch says
	/// `develop-<commit>`.
	#[serde(default, deserialize_with = "or_default")]
	pub version: String,
	/// The commit it was built from, or `local`.
	#[serde(default)]
	pub commit_tag: Option<String>,
	/// Whether a change of its settings waits for a restart.
	#[serde(default)]
	pub restart_required: bool,
}

/// One Sonarr server as Seerr is set up to use it. `SonarrSettings` in the source.
///
/// The server's API key is in the answer and is never read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one of Seerr's own on/off settings, read as Seerr writes it"
)]
pub struct SonarrServer {
	/// Seerr's id of the server, counted from 0.
	pub id: i64,
	/// The name the user gave it.
	#[serde(default)]
	pub name: Option<String>,
	/// The host Seerr reaches it at.
	#[serde(default)]
	pub hostname: Option<String>,
	/// The port.
	#[serde(default, deserialize_with = "or_default")]
	pub port: i64,
	/// Whether Seerr reaches it over TLS.
	#[serde(default)]
	pub use_ssl: bool,
	/// The path it is served under.
	#[serde(default)]
	pub base_url: Option<String>,
	/// Whether requests go to it when nothing else is chosen. One server can be the default for
	/// 4K and another for the rest.
	#[serde(default)]
	pub is_default: bool,
	/// Whether it is the server for 4K requests.
	#[serde(default, rename = "is4k")]
	pub is_4k: bool,
	/// The id, in Sonarr, of the quality profile a request gets.
	#[serde(default, deserialize_with = "or_default")]
	pub active_profile_id: i64,
	/// That profile's name, as it was when the user picked it.
	#[serde(default)]
	pub active_profile_name: Option<String>,
	/// The root folder a requested show goes to.
	#[serde(default)]
	pub active_directory: Option<String>,
	/// The id of the language profile, which only Sonarr 3 has.
	#[serde(default)]
	pub active_language_profile_id: Option<i64>,
	/// The ids, in Sonarr, of the tags a request gets.
	#[serde(default, deserialize_with = "or_default")]
	pub tags: Vec<i64>,
	/// The kind of series a requested show is added as.
	#[serde(default)]
	pub series_type: SeriesType,
	/// The kind of series a requested anime is added as.
	#[serde(default)]
	pub anime_series_type: SeriesType,
	/// The quality profile an anime request gets, when it differs.
	#[serde(default)]
	pub active_anime_profile_id: Option<i64>,
	/// That profile's name.
	#[serde(default)]
	pub active_anime_profile_name: Option<String>,
	/// The root folder a requested anime goes to, when it differs.
	#[serde(default)]
	pub active_anime_directory: Option<String>,
	/// The language profile of an anime request, which only Sonarr 3 has.
	#[serde(default)]
	pub active_anime_language_profile_id: Option<i64>,
	/// The tags an anime request gets.
	#[serde(default, deserialize_with = "or_default")]
	pub anime_tags: Vec<i64>,
	/// Whether a show is added with a folder per season.
	#[serde(default)]
	pub enable_season_folders: bool,
	/// Whether Sonarr is told to monitor the seasons that come later.
	#[serde(default)]
	pub monitor_new_items: MonitorNewItems,
	/// Whether Seerr scans the server for what it has.
	#[serde(default)]
	pub sync_enabled: bool,
	/// Whether a request is added without a search.
	#[serde(default)]
	pub prevent_search: bool,
	/// Whether a request is tagged with the user who made it.
	#[serde(default)]
	pub tag_requests: bool,
}

/// One Radarr server as Seerr is set up to use it. `RadarrSettings` in the source.
///
/// The server's API key is in the answer and is never read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
	clippy::struct_excessive_bools,
	reason = "each is one of Seerr's own on/off settings, read as Seerr writes it"
)]
pub struct RadarrServer {
	/// Seerr's id of the server, counted from 0.
	pub id: i64,
	/// The name the user gave it.
	#[serde(default)]
	pub name: Option<String>,
	/// The host Seerr reaches it at.
	#[serde(default)]
	pub hostname: Option<String>,
	/// The port.
	#[serde(default, deserialize_with = "or_default")]
	pub port: i64,
	/// Whether Seerr reaches it over TLS.
	#[serde(default)]
	pub use_ssl: bool,
	/// The path it is served under.
	#[serde(default)]
	pub base_url: Option<String>,
	/// Whether requests go to it when nothing else is chosen. One server can be the default for
	/// 4K and another for the rest.
	#[serde(default)]
	pub is_default: bool,
	/// Whether it is the server for 4K requests.
	#[serde(default, rename = "is4k")]
	pub is_4k: bool,
	/// The id, in Radarr, of the quality profile a request gets.
	#[serde(default, deserialize_with = "or_default")]
	pub active_profile_id: i64,
	/// That profile's name, as it was when the user picked it.
	#[serde(default)]
	pub active_profile_name: Option<String>,
	/// The root folder a requested movie goes to.
	#[serde(default)]
	pub active_directory: Option<String>,
	/// The ids, in Radarr, of the tags a request gets.
	#[serde(default, deserialize_with = "or_default")]
	pub tags: Vec<i64>,
	/// From when Radarr takes a movie as available, in Radarr's own words, such as `released`.
	/// Seerr keeps whatever text it was given.
	#[serde(default)]
	pub minimum_availability: Option<String>,
	/// Whether Seerr scans the server for what it has.
	#[serde(default)]
	pub sync_enabled: bool,
	/// Whether a request is added without a search.
	#[serde(default)]
	pub prevent_search: bool,
	/// Whether a request is tagged with the user who made it.
	#[serde(default)]
	pub tag_requests: bool,
}

/// A user, as far as a request or an issue names one. `User` in the source.
///
/// The e-mail address is in the answer and is never read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
	/// Seerr's id of the user.
	pub id: i64,
	/// The name Seerr shows for the user.
	#[serde(default)]
	pub display_name: Option<String>,
	/// The name the user picked in Seerr.
	#[serde(default)]
	pub username: Option<String>,
	/// The user's name in Jellyfin.
	#[serde(default)]
	pub jellyfin_username: Option<String>,
	/// The user's id in Jellyfin.
	#[serde(default)]
	pub jellyfin_user_id: Option<String>,
	/// The user's name in Plex.
	#[serde(default)]
	pub plex_username: Option<String>,
}

/// One season of a show, as Seerr tracks it. `Season` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Season {
	/// Seerr's id of the row.
	pub id: i64,
	/// The season's number. 0 is the specials.
	#[serde(default, deserialize_with = "or_default")]
	pub season_number: i64,
	/// What Seerr knows of it in the standard resolution.
	#[serde(default)]
	pub status: MediaStatus,
	/// What Seerr knows of it in 4K.
	#[serde(default, rename = "status4k")]
	pub status_4k: MediaStatus,
	/// When the row last changed.
	#[serde(default, deserialize_with = "lenient")]
	pub updated_at: Option<Timestamp>,
}

/// A movie or a show as Seerr tracks it. `Media` in the source, `MediaInfo` in the API.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
	/// Seerr's id of the row.
	pub id: i64,
	/// A movie or a show.
	#[serde(default)]
	pub media_type: MediaType,
	/// Its id at TMDB.
	#[serde(default, deserialize_with = "or_default")]
	pub tmdb_id: i64,
	/// Its id at the TVDB, for a show Seerr found there.
	#[serde(default)]
	pub tvdb_id: Option<i64>,
	/// Its id at `IMDb`.
	#[serde(default)]
	pub imdb_id: Option<String>,
	/// What Seerr knows of it in the standard resolution.
	#[serde(default)]
	pub status: MediaStatus,
	/// What Seerr knows of it in 4K.
	#[serde(default, rename = "status4k")]
	pub status_4k: MediaStatus,
	/// The seasons of a show. Empty for a movie, and for the media of a request or an issue in
	/// a list: Seerr sends the seasons only with [`Seerr::movie`](super::Seerr::movie) and
	/// [`Seerr::tv`](super::Seerr::tv).
	#[serde(default, deserialize_with = "or_default")]
	pub seasons: Vec<Season>,
	/// Seerr's id of the Sonarr or Radarr server that has it. [`SonarrServer::id`] or
	/// [`RadarrServer::id`].
	#[serde(default)]
	pub service_id: Option<i64>,
	/// The same for 4K.
	#[serde(default, rename = "serviceId4k")]
	pub service_id_4k: Option<i64>,
	/// Its id in that Sonarr or Radarr.
	#[serde(default)]
	pub external_service_id: Option<i64>,
	/// The same for 4K.
	#[serde(default, rename = "externalServiceId4k")]
	pub external_service_id_4k: Option<i64>,
	/// Its item id in Jellyfin, once Seerr found it there.
	#[serde(default)]
	pub jellyfin_media_id: Option<String>,
	/// The same for 4K.
	#[serde(default, rename = "jellyfinMediaId4k")]
	pub jellyfin_media_id_4k: Option<String>,
	/// When Seerr first heard of it.
	#[serde(default, deserialize_with = "lenient")]
	pub created_at: Option<Timestamp>,
	/// When the row last changed.
	#[serde(default, deserialize_with = "lenient")]
	pub updated_at: Option<Timestamp>,
	/// When it showed up in the library, as far as Seerr saw.
	#[serde(default, deserialize_with = "lenient")]
	pub media_added_at: Option<Timestamp>,
}

/// One season a request asks for. `SeasonRequest` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeasonRequest {
	/// Seerr's id of the row.
	pub id: i64,
	/// The season's number.
	#[serde(default, deserialize_with = "or_default")]
	pub season_number: i64,
	/// Where the request for this season stands.
	#[serde(default)]
	pub status: RequestStatus,
	/// When the row last changed.
	#[serde(default, deserialize_with = "lenient")]
	pub updated_at: Option<Timestamp>,
}

/// One request. `MediaRequest` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
	/// Seerr's id of the request.
	pub id: i64,
	/// Where it stands.
	#[serde(default)]
	pub status: RequestStatus,
	/// A movie or a show. `type` in the API.
	#[serde(default, rename = "type")]
	pub media_type: MediaType,
	/// Whether it asks for 4K: [`Media::status_4k`] is then the status that answers it.
	#[serde(default, rename = "is4k")]
	pub is_4k: bool,
	/// What it is for, without its seasons.
	#[serde(default)]
	pub media: Option<Media>,
	/// The seasons it asks for. Empty for a movie.
	#[serde(default, deserialize_with = "or_default")]
	pub seasons: Vec<SeasonRequest>,
	/// Who asked.
	#[serde(default)]
	pub requested_by: Option<User>,
	/// Who approved or declined it.
	#[serde(default)]
	pub modified_by: Option<User>,
	/// When it was made.
	#[serde(default, deserialize_with = "lenient")]
	pub created_at: Option<Timestamp>,
	/// When it last changed.
	#[serde(default, deserialize_with = "lenient")]
	pub updated_at: Option<Timestamp>,
	/// Seerr's id of the Sonarr or Radarr server it was sent to, when the user picked one.
	#[serde(default)]
	pub server_id: Option<i64>,
	/// The quality profile it was sent with, when the user picked one.
	#[serde(default)]
	pub profile_id: Option<i64>,
	/// That profile's name, which Seerr reads from the server. `None` when the server did not
	/// answer or no longer has the profile.
	#[serde(default)]
	pub profile_name: Option<String>,
	/// The root folder it was sent with, when the user picked one.
	#[serde(default)]
	pub root_folder: Option<String>,
	/// The tags it was sent with.
	#[serde(default, deserialize_with = "or_default")]
	pub tags: Vec<i64>,
	/// Whether Seerr made it from a watchlist, without a user asking.
	#[serde(default)]
	pub is_auto_request: bool,
}

/// One issue a user reported. `Issue` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
	/// Seerr's id of the issue.
	pub id: i64,
	/// What it is about.
	#[serde(default)]
	pub issue_type: IssueType,
	/// Where it stands.
	#[serde(default)]
	pub status: IssueStatus,
	/// The season it is about, or 0 for all of them, and for a movie.
	#[serde(default, deserialize_with = "or_default")]
	pub problem_season: i64,
	/// The episode it is about, or 0 for all of them.
	#[serde(default, deserialize_with = "or_default")]
	pub problem_episode: i64,
	/// What it is about, without its seasons.
	#[serde(default)]
	pub media: Option<Media>,
	/// Who reported it.
	#[serde(default)]
	pub created_by: Option<User>,
	/// Who last changed it.
	#[serde(default)]
	pub modified_by: Option<User>,
	/// When it was reported.
	#[serde(default, deserialize_with = "lenient")]
	pub created_at: Option<Timestamp>,
	/// When it last changed.
	#[serde(default, deserialize_with = "lenient")]
	pub updated_at: Option<Timestamp>,
}

/// One page of a paged list. `PaginatedResponse` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", bound(deserialize = "T: Deserialize<'de>"))]
pub(super) struct PageEnvelope<T> {
	#[serde(default)]
	pub page_info: PageInfo,
	#[serde(default = "Vec::new", deserialize_with = "or_default")]
	pub results: Vec<T>,
}

/// The counts of a paged list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub(super) struct PageInfo {
	/// How many records the whole list holds.
	#[serde(default)]
	pub results: u64,
}

/// The details of a movie or a show, as far as they hold what Seerr tracks of it.
/// `MovieDetails` and `TvDetails` in the source.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Details {
	/// Absent for a title Seerr has no row for.
	#[serde(default)]
	pub media_info: Option<Media>,
}
