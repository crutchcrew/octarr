//! The Jellyfin tentacle: reads of the libraries, their settings, the users' playback settings
//! and the items with the streams of their files.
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
//! - Each request is a `GET` that was read in the controller that serves it, and none changes
//!   anything in Jellyfin. One `GET` that would is left alone: `/Items/{id}` refreshes the
//!   metadata of a person it has little about, so one item is read through `/Items?ids=`.
//! - Jellyfin cannot filter items by a provider's id or by a path. [`Jellyfin::items`] walks a
//!   library once and indexes it: its documentation says what that costs.
//!
//! Two writes send a whole object back: a library's options and a user's configuration. Each takes
//! a `WritePermit` aimed at that one library or user, and the caller sends what it read with only
//! its changes in it. [`LibraryOptions`] and [`UserConfiguration`] are read so that such a write
//! returns every field Jellyfin sent.

mod index;
mod models;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use octarr_core::actions::WritePermit;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::cache::Cache;
use crate::contract::{Contract, Drift, VersionRange};
use crate::health::{Base, Health, Kind, Tentacle, TentacleId};
use crate::http::{Client, Connector, Credential, Error, Method, Request, Secret, Settings};
use crate::paging::{self, Page, Walk};
use crate::settings_write::{operation, spend, target};
use crate::{BoxFuture, Instant};

pub use index::LibraryItems;
pub use models::{
	CollectionType, EmbeddedSubtitles, Item, ItemKind, LibraryOptions, LocationType, MediaPath,
	MediaStream, RefreshStatus, StreamKind, SubtitleMode, SystemInfo, User, UserConfiguration,
	UserPolicy, VirtualFolder,
};

use models::ItemsPage;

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

/// A read of items with the fields the tentacle models, and without the per-user data and the
/// images it does not.
fn items_request() -> Request {
	Request::get("/Items")
		.query("fields", ITEM_FIELDS)
		.query("enableUserData", false)
		.query("enableImages", false)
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
