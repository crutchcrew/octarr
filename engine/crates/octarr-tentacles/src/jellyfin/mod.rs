//! The Jellyfin tentacle: reads of the libraries, their settings, the users' playback settings
//! the items with the streams of their files, and the live TV guide, and a few writes.
//!
//! Every path, parameter and field here was checked against the controllers and the model
//! classes in Jellyfin's source (`jellyfin/jellyfin`) at the tag `v12.4`. The parts the tentacle
//! leans on (how the `Authorization` header is read, the parameters of `/Items`, and the two
//! objects it keeps whole) were compared with `v10.11.9` and are the same there.
//!
//! - The credential is an API key, sent as `Authorization: MediaBrowser Token="<key>"`. The
//!   header can also carry `Client`, `Device`, `DeviceId` and `Version`, and none is sent: the
//!   source requires none, it fills them in itself for an API key, and for a user's token it
//!   would rename that user's device to whatever was sent.
//! - Each read is a `GET` that was read in the controller that serves it, and none changes
//!   anything in Jellyfin. One `GET` that would is left alone: `/Items/{id}` refreshes the
//!   metadata of a person it has little about, so one item is read through `/Items?ids=`.
//! - Jellyfin cannot filter items by a provider's id or by a path. [`Jellyfin::items`] walks a
//!   library once and indexes it: its documentation says what that costs.
//!
//! Each write takes a `WritePermit` the action kernel lent for that one request, spent for its
//! [`operation`], this instance and the one path, item, library or user it names:
//!
//! - [`Jellyfin::media_updated`] tells Jellyfin a file under one path changed, as Sonarr and
//!   Radarr do after an import, so it scans that path and nothing else.
//! - [`Jellyfin::refresh_item`] refreshes one item's metadata or images, as the dashboard's
//!   "Refresh metadata" does, by the modes of [`ItemRefresh`].
//! - [`Jellyfin::set_primary_image`] gives one item a picture, as the dashboard's image editor does.
//! - [`Jellyfin::set_library_options`] and [`Jellyfin::set_user_configuration`] send a library's
//!   options or a user's configuration back whole, as the caller read it with only its changes in
//!   it. [`LibraryOptions`] and [`UserConfiguration`] are read so that such a write returns every
//!   field Jellyfin sent.

mod index;
mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use octarr_core::actions::{WritePermit, WriteSpend};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::cache::Cache;
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Client, Connector, Credential, Error, Method, Request, Secret, Settings};
use crate::paging::{self, Page, Walk};
use crate::settings_write::{spend, target};
use crate::{BoxFuture, Instant};

pub use index::LibraryItems;
pub use models::{
	CollectionType, EmbeddedSubtitles, Item, ItemKind, LibraryOptions, LocationType, MediaPath,
	MediaStream, Programme, RefreshStatus, StreamKind, SubtitleMode, SystemInfo, User,
	UserConfiguration, UserPolicy, VirtualFolder,
};

use models::ItemsPage;

/// The operations of a Jellyfin, by the names of its write methods: what a playbook declares with
/// `Playbook::writes`, and what a permit allows.
pub mod operation {
	pub use crate::settings_write::operation::{SET_LIBRARY_OPTIONS, SET_USER_CONFIGURATION};

	pub const MEDIA_UPDATED: &str = "media_updated";
	pub const REFRESH_ITEM: &str = "refresh_item";
	pub const SET_PRIMARY_IMAGE: &str = "set_primary_image";
}

/// The kind of target a write permit names a path by, for [`Jellyfin::media_updated`]: the path
/// as Jellyfin sees it.
pub const PATH_TARGET: &str = "jellyfin_path";

/// The kind of target a write permit names an item by, for [`Jellyfin::refresh_item`] and
/// [`Jellyfin::set_primary_image`]: its id in 32 hex digits, lower case, without hyphens.
pub const ITEM_TARGET: &str = "jellyfin_item";

/// A picture as Jellyfin serves it.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
	/// What it is, such as `image/jpeg`.
	pub content_type: String,
	/// The file.
	pub bytes: Vec<u8>,
}

/// Prints the type and the size, not the file.
impl std::fmt::Debug for Image {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Image")
			.field("content_type", &self.content_type)
			.field("length", &self.bytes.len())
			.finish()
	}
}

/// How much of one kind of an item's data a refresh reads again. `MetadataRefreshMode` in the
/// source, which uses the same words for images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
	/// Nothing.
	None,
	/// Only whether what Jellyfin holds is still there.
	ValidationOnly,
	/// What is missing, from the local files and the providers.
	Default,
	/// Everything, from the local files and the providers.
	FullRefresh,
}

impl RefreshMode {
	/// The word Jellyfin reads.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::None => "None",
			Self::ValidationOnly => "ValidationOnly",
			Self::Default => "Default",
			Self::FullRefresh => "FullRefresh",
		}
	}
}

/// What a refresh of one item reads again, and whether it replaces what Jellyfin holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemRefresh {
	/// How much of the metadata.
	pub metadata: RefreshMode,
	/// How much of the images.
	pub images: RefreshMode,
	/// Whether the metadata read replaces every field, a name a user edited included.
	pub replace_all_metadata: bool,
	/// Whether the images read replace every image Jellyfin holds.
	pub replace_all_images: bool,
}

impl ItemRefresh {
	/// The images alone, the missing ones fetched again, and nothing replaced: for an item that
	/// lost its poster. A name or anything else a user edited stays as it is.
	pub const IMAGES_ONLY: Self = Self {
		metadata: RefreshMode::None,
		images: RefreshMode::FullRefresh,
		replace_all_metadata: false,
		replace_all_images: false,
	};
}

/// The versions of Jellyfin that serve the API this tentacle was written for. Jellyfin went from
/// 10.11 to 12.
const VERSIONS: VersionRange = VersionRange {
	min: &[10, 11],
	below: &[13],
};

/// What Jellyfin calls its product in `System/Info`. Emby answers the same path with its own.
const PRODUCT_NAME: &str = "Jellyfin Server";

/// The fields of an item that Jellyfin sends only when asked. The numbers, the ids of the show
/// and the season and the running time come without asking.
const ITEM_FIELDS: &str = "Path,ProviderIds,MediaStreams,DateCreated,ParentId";

/// How many hex digits an item's id has.
const ID_DIGITS: usize = 32;

/// How long the tentacle keeps what it read, and how it walks a library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
	/// How long the libraries and their settings stay fresh. They change when a user edits a
	/// library, and their refresh status changes while a scan runs.
	pub libraries_ttl: Duration,
	/// How long the users stay fresh. They change when a user edits their playback settings.
	pub users_ttl: Duration,
	/// How long the items of a library stay fresh. A walk of a large library is many requests,
	/// so this is the longest of the three.
	pub items_ttl: Duration,
	/// How a library is walked.
	pub walk: Walk,
}

impl Default for Options {
	fn default() -> Self {
		Self {
			libraries_ttl: Duration::from_secs(60),
			users_ttl: Duration::from_secs(60),
			items_ttl: Duration::from_secs(300),
			walk: Walk::default(),
		}
	}
}

/// What one walk of a library is kept under: the library's id and the kinds, in order.
type ItemsKey = (String, Vec<ItemKind>);

/// One Jellyfin.
///
/// The lists come back behind an [`Arc`]: every caller inside the freshness window shares one
/// copy.
#[derive(Debug)]
pub struct Jellyfin {
	base: Base,
	virtual_folders: Cache<(), Arc<Vec<VirtualFolder>>>,
	users: Cache<(), Arc<Vec<User>>>,
	items: Cache<ItemsKey, Arc<LibraryItems>>,
	walk: Walk,
}

impl Jellyfin {
	/// The connection settings of a Jellyfin at `base_url` that takes `api_key`.
	///
	/// The key is one made under the dashboard's API keys. It reads everything, with no user
	/// behind it.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] when `base_url` is not a plain HTTP or HTTPS address.
	pub fn settings(base_url: &str, api_key: Secret) -> Result<Settings, Error> {
		Settings::new(base_url, Credential::MediaBrowser(api_key))
	}

	/// The tentacle for the Jellyfin the configuration calls `instance`.
	#[must_use]
	pub fn new(
		connector: &Connector,
		instance: &str,
		settings: Settings,
		options: Options,
	) -> Self {
		let base = Base::new(
			connector,
			TentacleId::new(Kind::Jellyfin, instance),
			settings,
		);
		let client = base.client();

		Self {
			virtual_folders: list(client, options.libraries_ttl, "/Library/VirtualFolders"),
			users: list(client, options.users_ttl, "/Users"),
			items: walked(client, options.items_ttl, options.walk),
			walk: options.walk,
			base,
		}
	}

	/// What Jellyfin says about itself. Never cached: the probe reads the version from it.
	///
	/// Jellyfin asks for the key here, so a probe shows a key it refuses.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn system_info(&self, deadline: Instant) -> Result<SystemInfo, Error> {
		self.base
			.client()
			.json(Request::get("/System/Info"), deadline)
			.await
	}

	/// Every library, with its folders and its settings.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn virtual_folders(
		&self,
		deadline: Instant,
	) -> Result<Arc<Vec<VirtualFolder>>, Error> {
		self.virtual_folders.get(&(), deadline).await
	}

	/// Every user, with what each set for playback: the audio and subtitle languages, whether
	/// the file's default audio track plays, and when subtitles show.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn users(&self, deadline: Instant) -> Result<Arc<Vec<User>>, Error> {
		self.users.get(&(), deadline).await
	}

	/// Every item of the library `library_id` that is one of `kinds`, at any depth, with its
	/// path, its provider ids and the streams of its file, indexed for lookups by id, by path
	/// and by provider id. `library_id` is a [`VirtualFolder::item_id`].
	///
	/// # What it costs
	///
	/// Jellyfin has no filter by path or by a provider's id, so the lookup is a walk of the
	/// whole library. A library of N such items is ⌈N / page size⌉ requests, and an empty one is
	/// one request. With the default page of 250 items:
	///
	/// | items in the library | requests per walk |
	/// |---------------------:|------------------:|
	/// |                    0 |                 1 |
	/// |                  250 |                 1 |
	/// |                5,000 |                20 |
	/// |               40,000 |               160 |
	///
	/// A library that changes while it is walked is walked again, [`Walk::max_walks`] times at
	/// the most, so the worst case is three times the table with the default of 3. A page
	/// carries the streams of every file on it, a few kilobytes an item.
	///
	/// The walk is kept for [`Options::items_ttl`] under the library and the kinds, in any
	/// order, and callers that ask for the same ones while it runs share it. Every lookup on the
	/// answer is then local. A walk stops after [`Walk::max_pages`] pages, 100,000 items by
	/// default: a larger library comes back with [`LibraryItems::shift_seen`] set, because items
	/// are missing from it.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, when `library_id` is not an id, `kinds` is empty,
	/// or one of `kinds` is an unknown one that is not a name. Any [`Error`] of a page's
	/// request: Jellyfin answers 400 for a library it does not have, such as one that was
	/// removed, which is [`Error::Status`].
	pub async fn items(
		&self,
		library_id: &str,
		kinds: &[ItemKind],
		deadline: Instant,
	) -> Result<Arc<LibraryItems>, Error> {
		let library = item_id(library_id)?;
		let mut kinds = kinds.to_vec();

		kinds.sort_by(|a, b| a.as_str().cmp(b.as_str()));
		kinds.dedup();

		if kinds.is_empty() {
			return Err(Error::Invalid("no kind of item was asked for"));
		}

		if !kinds.iter().all(is_a_name) {
			return Err(Error::Invalid("a kind of item is not a name"));
		}

		self.items.get(&(library, kinds), deadline).await
	}

	/// One item, by its id, with the same fields as [`Jellyfin::items`], or `None` when Jellyfin
	/// has no such item. One request, never cached.
	///
	/// It asks `/Items?ids=` and not `/Items/{id}`: that route reads through a user, which an
	/// API key is not, and it refreshes the metadata of a person it has little about.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, when `id` is not an id. Any [`Error`] of the
	/// request.
	pub async fn item(&self, id: &str, deadline: Instant) -> Result<Option<Item>, Error> {
		let request = items_request().query("ids", item_id(id)?);
		let page: ItemsPage = self.base.client().json(request, deadline).await?;

		Ok(page.items.into_iter().next())
	}

	/// Every programme of the live TV guide that has not ended, soonest first. Empty for a
	/// Jellyfin without live TV. Never cached: the guide moves on by itself.
	///
	/// A guide is walked in pages as a library is, one request for each 250 programmes by default.
	///
	/// # Errors
	///
	/// Any [`Error`] of a page's request.
	pub async fn programmes(&self, deadline: Instant) -> Result<Vec<Programme>, Error> {
		let client = self.base.client();
		let fetch = |page: u32, page_size: u32| {
			let start = u64::from(page.saturating_sub(1)) * u64::from(page_size);
			let request = with_primary_image(Request::get("/LiveTv/Programs"))
				.query("hasAired", false)
				.query("sortBy", "StartDate")
				.query("sortOrder", "Ascending")
				.query("enableTotalRecordCount", true)
				.query("startIndex", start)
				.query("limit", page_size);

			async move {
				let page: ItemsPage<Programme> = client.json(request, deadline).await?;

				Ok(Page {
					total: page.total_record_count,
					records: page.items,
				})
			}
		};

		paging::collect(self.walk, |one: &Programme| one.id.clone(), fetch)
			.await
			.map(|paged| paged.records)
	}

	/// The primary image of the item `id`, as Jellyfin holds it. Never cached.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, when `id` is not an id. [`Error::Decode`] when what
	/// came is not a picture. Any [`Error`] of the request: Jellyfin answers 404 for an item
	/// without one.
	pub async fn primary_image(&self, id: &str, deadline: Instant) -> Result<Image, Error> {
		let request = Request::get(format!("/Items/{}/Images/Primary", item_id(id)?))
			.keep_header("content-type");

		self.base
			.client()
			.run(request, deadline, |response| {
				let content_type = response
					.header("content-type")
					.filter(|kind| kind.starts_with("image/"))
					.map(str::to_owned);

				match content_type {
					Some(content_type) if !response.body.is_empty() => Ok(Image {
						content_type,
						bytes: response.body,
					}),
					_ => Err(Error::Decode("the answer is not a picture".to_owned())),
				}
			})
			.await
	}

	/// Every library's name, item id and options as Jellyfin writes them, with every field it
	/// sent. Never cached: a write sends the options back.
	///
	/// # Errors
	///
	/// Any [`Error`] of the request.
	pub async fn library_options_raw(
		&self,
		deadline: Instant,
	) -> Result<Vec<(String, String, Value)>, Error> {
		let folders: Vec<Value> = self
			.base
			.client()
			.json(Request::get("/Library/VirtualFolders"), deadline)
			.await?;

		Ok(folders
			.into_iter()
			.filter_map(|mut folder| {
				let name = folder.get("Name")?.as_str()?.to_owned();
				let id = folder.get("ItemId")?.as_str()?.to_owned();
				let options = folder
					.get_mut("LibraryOptions")
					.map_or(Value::Null, Value::take);

				Some((name, id, options))
			})
			.collect())
	}

	/// Replaces the options of the library `item_id` with `options`. The permit is aimed at the
	/// library.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for an id that is not a Jellyfin id or a permit for another library,
	/// before anything is sent; any [`Error`] of the request.
	pub async fn set_library_options(
		&self,
		permit: &WritePermit,
		item_id: &str,
		options: &Value,
		deadline: Instant,
	) -> Result<(), Error> {
		let client = self.base.client();
		let id = self::item_id(item_id)?;
		let spend = spend(
			permit,
			operation::SET_LIBRARY_OPTIONS,
			client,
			(target::LIBRARY, item_id),
		)?;
		let body = json!({ "Id": id, "LibraryOptions": options });
		let request = Request::write(
			spend,
			Method::POST,
			"/Library/VirtualFolders/LibraryOptions",
		)
		.json(&body);
		let sent = client.send(request, deadline).await.map(drop);

		self.virtual_folders.invalidate(&());

		sent
	}

	/// The configuration of the user `user_id` as Jellyfin writes it, with every field it sent;
	/// null when the user has none. Never cached: a write sends it back.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, for an id that is not a Jellyfin id; any [`Error`]
	/// of the request.
	pub async fn user_configuration_raw(
		&self,
		user_id: &str,
		deadline: Instant,
	) -> Result<Value, Error> {
		let path = format!("/Users/{}", self::item_id(user_id)?);
		let mut user: Value = self
			.base
			.client()
			.json(Request::get(path), deadline)
			.await?;

		Ok(user
			.get_mut("Configuration")
			.map_or(Value::Null, Value::take))
	}

	/// Replaces the configuration of the user `user_id` with `configuration`. The permit is
	/// aimed at the user.
	///
	/// # Errors
	///
	/// [`Error::Invalid`] for an id that is not a Jellyfin id or a permit for another user, before
	/// anything is sent; any [`Error`] of the request.
	pub async fn set_user_configuration(
		&self,
		permit: &WritePermit,
		user_id: &str,
		configuration: &Value,
		deadline: Instant,
	) -> Result<(), Error> {
		let client = self.base.client();
		let id = self::item_id(user_id)?;
		let spend = spend(
			permit,
			operation::SET_USER_CONFIGURATION,
			client,
			(target::USER, user_id),
		)?;
		let request = Request::write(spend, Method::POST, "/Users/Configuration")
			.query("userId", id)
			.json(configuration);
		let sent = client.send(request, deadline).await.map(drop);

		self.users.invalidate(&());

		sent
	}

	/// Tells Jellyfin that what is at `path` changed, so it scans that path: what Sonarr and
	/// Radarr send after an import. One `POST /Library/Media/Updated` with the one path, marked
	/// `Modified`. Jellyfin answers before it scans, so what it finds shows in a later read.
	///
	/// The cached walks are dropped: a read after this one asks again.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, when `path` is empty or not absolute, or the permit
	/// is not for [`operation::MEDIA_UPDATED`] at this instance on the `(`[`PATH_TARGET`]`,
	/// path)`. Any [`Error`] of the request.
	pub async fn media_updated(
		&self,
		permit: &WritePermit,
		path: &str,
		deadline: Instant,
	) -> Result<(), Error> {
		if path.is_empty() || !path.starts_with('/') {
			return Err(Error::Invalid("the path is not an absolute path"));
		}

		let spend = self.spend(permit, operation::MEDIA_UPDATED, (PATH_TARGET, path))?;
		let request = Request::write(spend, Method::POST, "/Library/Media/Updated").json(&json!({
			"Updates": [{ "Path": path, "UpdateType": "Modified" }],
		}));
		let sent = self.base.client().send(request, deadline).await.map(drop);

		self.forget_items();
		sent
	}

	/// Refreshes the one item `id` as `refresh` says: one `POST /Items/{id}/Refresh`. Jellyfin
	/// queues the refresh and answers, so what it changes shows in a later read.
	///
	/// The cached walks are dropped: a read after this one asks again.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, when `id` is not an id, or the permit is not for
	/// [`operation::REFRESH_ITEM`] at this instance on the `(`[`ITEM_TARGET`]`, id)`, the id in
	/// 32 lower-case hex digits. Any [`Error`] of the request: Jellyfin answers 404 for an item
	/// it does not have.
	pub async fn refresh_item(
		&self,
		permit: &WritePermit,
		id: &str,
		refresh: ItemRefresh,
		deadline: Instant,
	) -> Result<(), Error> {
		let id = item_id(id)?;
		let spend = self.spend(permit, operation::REFRESH_ITEM, (ITEM_TARGET, &id))?;
		let request = Request::write(spend, Method::POST, format!("/Items/{id}/Refresh"))
			.query("metadataRefreshMode", refresh.metadata.as_str())
			.query("imageRefreshMode", refresh.images.as_str())
			.query("replaceAllMetadata", refresh.replace_all_metadata)
			.query("replaceAllImages", refresh.replace_all_images);
		let sent = self.base.client().send(request, deadline).await.map(drop);

		self.forget_items();
		sent
	}

	/// Makes `image` the primary image of the one item `id`, in place of any it has: one
	/// `POST /Items/{id}/Images/Primary`. Jellyfin keeps the picture before it answers.
	///
	/// The body is the file in base64, which the API's description does not say: Jellyfin decodes
	/// whatever comes, and answers the plain file with a 500.
	///
	/// The cached walks are dropped: a read after this one asks again.
	///
	/// # Errors
	///
	/// [`Error::Invalid`], and nothing sent, when `id` is not an id, or the permit is not for
	/// [`operation::SET_PRIMARY_IMAGE`] at this instance on the `(`[`ITEM_TARGET`]`, id)`, the id
	/// in 32 lower-case hex digits. Any [`Error`] of the request: Jellyfin answers 404 for an item
	/// it does not have.
	pub async fn set_primary_image(
		&self,
		permit: &WritePermit,
		id: &str,
		image: &Image,
		deadline: Instant,
	) -> Result<(), Error> {
		let id = item_id(id)?;
		let spend = self.spend(permit, operation::SET_PRIMARY_IMAGE, (ITEM_TARGET, &id))?;
		let request = Request::write(spend, Method::POST, format!("/Items/{id}/Images/Primary"))
			.raw(
				&image.content_type,
				BASE64.encode(&image.bytes).into_bytes(),
			);
		let sent = self.base.client().send(request, deadline).await.map(drop);

		self.forget_items();
		sent
	}

	/// Drops every walk of a library the tentacle keeps, so the next [`Jellyfin::items`] asks
	/// Jellyfin again. A write calls this itself; a caller that knows Jellyfin changed by
	/// another way can too. Sends nothing.
	pub fn forget_items(&self) {
		self.items.invalidate_all();
	}

	/// One request's spend from `permit`, refused before anything is built.
	fn spend(
		&self,
		permit: &WritePermit,
		operation: &str,
		target: (&str, &str),
	) -> Result<WriteSpend, Error> {
		permit
			.take(operation, &self.base.id().instance, target)
			.map_err(|refusal| Error::Invalid(refusal.as_str()))
	}
}

/// `id` as Jellyfin writes an item's id: 32 hex digits in lower case. A caller may hold it with
/// hyphens. Anything else is refused, because a comma in the `ids` parameter would ask for a
/// second item.
fn item_id(id: &str) -> Result<String, Error> {
	let digits: String = id
		.chars()
		.filter(|letter| *letter != '-')
		.map(|letter| letter.to_ascii_lowercase())
		.collect();

	if digits.len() == ID_DIGITS && digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
		Ok(digits)
	} else {
		Err(Error::Invalid("the id is not a Jellyfin item id"))
	}
}

/// Whether `kind` can go in the list of kinds, which Jellyfin splits at each comma.
fn is_a_name(kind: &ItemKind) -> bool {
	let name = kind.as_str();

	!name.is_empty() && name.bytes().all(|letter| letter.is_ascii_alphanumeric())
}

/// A read of items with the fields the tentacle models, and without the per-user data it does
/// not.
fn items_request() -> Request {
	with_primary_image(Request::get("/Items").query("fields", ITEM_FIELDS))
}

/// `request` for items without the per-user data. Of the images only the tag of the primary one is
/// asked for, which says whether there is one.
fn with_primary_image(request: Request) -> Request {
	request
		.query("enableUserData", false)
		.query("enableImages", true)
		.query("enableImageTypes", "Primary")
		.query("imageTypeLimit", 1)
}

/// A cache of a list Jellyfin returns whole.
fn list<T>(client: &Client, ttl: Duration, path: &'static str) -> Cache<(), Arc<Vec<T>>>
where
	T: DeserializeOwned + PartialEq + Send + Sync + 'static,
{
	let client = client.clone();

	Cache::new(ttl, move |&(), deadline| {
		let client = client.clone();

		Box::pin(async move {
			client
				.json(Request::get(path), deadline)
				.await
				.map(Arc::new)
		})
	})
}

/// A cache of the walks of a library, one per library and set of kinds.
///
/// The items are asked for oldest first by the date Jellyfin first saw them, so a new file
/// lands on the last page and the pages before it hold still. Jellyfin breaks a tie on that date
/// by the sort name.
fn walked(client: &Client, ttl: Duration, walk: Walk) -> Cache<ItemsKey, Arc<LibraryItems>> {
	let client = client.clone();

	Cache::new(ttl, move |(library, kinds): &ItemsKey, deadline| {
		let client = client.clone();
		let library = library.clone();
		let kinds = kinds
			.iter()
			.map(ItemKind::as_str)
			.collect::<Vec<_>>()
			.join(",");

		Box::pin(async move {
			let fetch = |page: u32, page_size: u32| {
				let start = u64::from(page.saturating_sub(1)) * u64::from(page_size);
				let request = items_request()
					.query("parentId", &library)
					.query("includeItemTypes", &kinds)
					.query("recursive", true)
					.query("sortBy", "DateCreated")
					.query("sortOrder", "Ascending")
					.query("enableTotalRecordCount", true)
					.query("startIndex", start)
					.query("limit", page_size);
				let client = &client;

				async move {
					let page: ItemsPage = client.json(request, deadline).await?;

					Ok(Page {
						total: page.total_record_count,
						records: page.items,
					})
				}
			};

			paging::collect(walk, |item: &Item| item.id.clone(), fetch)
				.await
				.map(|paged| Arc::new(LibraryItems::new(paged)))
		})
	})
}

impl Tentacle for Jellyfin {
	fn id(&self) -> &TentacleId {
		self.base.id()
	}

	fn traffic(&self) -> crate::http::Traffic {
		self.base.traffic()
	}

	fn health(&self) -> Health {
		self.base.health()
	}

	fn probe(&self, deadline: Instant) -> BoxFuture<'_, Health> {
		Box::pin(self.base.probe(self, deadline))
	}
}

impl Contract for Jellyfin {
	fn version(&self, deadline: Instant) -> BoxFuture<'_, Result<String, Error>> {
		Box::pin(async move { Ok(self.system_info(deadline).await?.version) })
	}

	/// Compares the version and the product's name: Emby grew from the same code and answers
	/// the same path, so a tentacle pointed at one would otherwise pass.
	fn check<'a>(
		&'a self,
		version: &'a str,
		deadline: Instant,
	) -> BoxFuture<'a, Result<Vec<Drift>, Error>> {
		Box::pin(async move {
			let info = self.system_info(deadline).await?;
			let mut drifts: Vec<Drift> = VERSIONS.drift("version", version).into_iter().collect();

			if let Some(name) = info.product_name.filter(|name| name != PRODUCT_NAME) {
				drifts.push(Drift {
					what: "product name".to_owned(),
					expected: PRODUCT_NAME.to_owned(),
					found: name,
				});
			}

			Ok(drifts)
		})
	}
}
