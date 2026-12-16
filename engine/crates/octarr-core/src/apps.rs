//! The apps of the stack, as the head names them and hands them out.
//!
//! - [`Kind`] is which app a tentacle reaches into. A service declares the kinds it needs, the
//!   config directory names the kind of each app, and the tentacles carry it in their id.
//! - [`Apps`] is the set of clients built for the configured apps at one moment. It is typed by
//!   the client: `apps.all::<Sonarr>()` gives every Sonarr, `apps.get::<Sonarr>("main")` the one
//!   the configuration calls `main`. A client type says which kind it is by implementing
//!   [`AppClient`], which every tentacle does.
//!
//! This crate knows no client: the tentacles depend on it, not the other way around. The head
//! builds the clients and puts them in an [`Apps`]; a service gets the ones of the kinds it
//! declared through its [`Context`](crate::service::Context).

use std::any::Any;
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use serde::Serialize;

use crate::notify::Redactor;

/// The app a tentacle reaches into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(export_to = "kind.ts"))]
pub enum Kind {
	/// Bazarr
	Bazarr,
	/// FlareSolverr
	FlareSolverr,
	/// gluetun
	Gluetun,
	/// Jellyfin
	Jellyfin,
	/// ntfy
	Ntfy,
	/// Prowlarr
	Prowlarr,
	/// qBittorrent
	QBittorrent,
	/// Radarr
	Radarr,
	/// Seerr
	Seerr,
	/// Sonarr
	Sonarr,
	/// Transmission
	Transmission,
}

impl Kind {
	/// Every kind, in the order of their names.
	pub const ALL: [Self; 11] = [
		Self::Bazarr,
		Self::FlareSolverr,
		Self::Gluetun,
		Self::Jellyfin,
		Self::Ntfy,
		Self::Prowlarr,
		Self::QBittorrent,
		Self::Radarr,
		Self::Seerr,
		Self::Sonarr,
		Self::Transmission,
	];

	/// The kind in lower case, as the configuration, counters and logs name it.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Bazarr => "bazarr",
			Self::FlareSolverr => "flaresolverr",
			Self::Gluetun => "gluetun",
			Self::Jellyfin => "jellyfin",
			Self::Ntfy => "ntfy",
			Self::Prowlarr => "prowlarr",
			Self::QBittorrent => "qbittorrent",
			Self::Radarr => "radarr",
			Self::Seerr => "seerr",
			Self::Sonarr => "sonarr",
			Self::Transmission => "transmission",
		}
	}

	/// The app's name as its makers write it, for a page.
	#[must_use]
	pub const fn title(self) -> &'static str {
		match self {
			Self::Bazarr => "Bazarr",
			Self::FlareSolverr => "FlareSolverr",
			Self::Gluetun => "gluetun",
			Self::Jellyfin => "Jellyfin",
			Self::Ntfy => "ntfy",
			Self::Prowlarr => "Prowlarr",
			Self::QBittorrent => "qBittorrent",
			Self::Radarr => "Radarr",
			Self::Seerr => "Seerr",
			Self::Sonarr => "Sonarr",
			Self::Transmission => "Transmission",
		}
	}

	/// The kind [`as_str`](Self::as_str) writes as `word`; `None` for any other word.
	#[must_use]
	pub fn parse(word: &str) -> Option<Self> {
		Self::ALL.into_iter().find(|kind| kind.as_str() == word)
	}
}

impl fmt::Display for Kind {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// A client of one kind of app: what [`Apps`] is typed by. Every tentacle implements it, so
/// asking for a client type is asking for a kind.
pub trait AppClient: Any + Send + Sync {
	/// The app this client reaches into.
	const KIND: Kind;
}

/// One client and the name the configuration gives its app.
pub struct Named<T: ?Sized> {
	/// The app's name, unique among all configured apps.
	pub name: Arc<str>,
	/// The client. Two holders of the same app hold the same one.
	pub client: Arc<T>,
}

impl<T: ?Sized> Clone for Named<T> {
	fn clone(&self) -> Self {
		Self {
			name: Arc::clone(&self.name),
			client: Arc::clone(&self.client),
		}
	}
}

impl<T: ?Sized> fmt::Debug for Named<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Named")
			.field("name", &self.name)
			.finish_non_exhaustive()
	}
}

#[derive(Clone)]
struct Entry {
	kind: Kind,
	name: Arc<str>,
	client: Arc<dyn Any + Send + Sync>,
}

/// The clients of the configured apps at one moment, by kind and by name. Cheap to clone: clones
/// share the clients.
///
/// A set never changes. When the configuration is reloaded the head makes a new one, in which an
/// app whose settings did not change keeps its client.
#[derive(Clone, Default)]
pub struct Apps {
	/// Sorted by name, which is unique.
	entries: Arc<Vec<Entry>>,
	/// Hides the credential of every configured app, of every kind, also in the set a service
	/// gets: what a service shows may hold an app's text, and an app's text may hold a key.
	redactor: Arc<Redactor>,
}

impl fmt::Debug for Apps {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_list()
			.entries(
				self.entries
					.iter()
					.map(|entry| format!("{}/{}", entry.kind, entry.name)),
			)
			.finish()
	}
}

impl Apps {
	/// No apps.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// This set with `client` as the app `name`. A second app of the same name replaces the
	/// first: the configuration's validator is what keeps names unique.
	#[must_use]
	pub fn with<T: AppClient>(self, name: &str, client: Arc<T>) -> Self {
		let mut entries: Vec<Entry> = self
			.entries
			.iter()
			.filter(|entry| &*entry.name != name)
			.cloned()
			.collect();

		entries.push(Entry {
			kind: T::KIND,
			name: Arc::from(name),
			client,
		});
		entries.sort_by(|a, b| a.name.cmp(&b.name));

		Self {
			entries: Arc::new(entries),
			redactor: Arc::clone(&self.redactor),
		}
	}

	/// This set, hiding `secrets`, the credentials of every configured app, in what
	/// [`redactor`](Self::redactor) scrubs.
	#[must_use]
	pub fn with_secrets<'a>(self, secrets: impl IntoIterator<Item = &'a str>) -> Self {
		Self {
			entries: self.entries,
			redactor: Arc::new(Redactor::new(secrets)),
		}
	}

	/// What scrubs the credentials of every configured app out of a text, whatever kinds this
	/// set was narrowed to. It never gives a credential back.
	#[must_use]
	pub fn redactor(&self) -> &Redactor {
		&self.redactor
	}

	/// Whether no app is configured.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.entries.is_empty()
	}

	/// The kinds that have at least one app.
	#[must_use]
	pub fn kinds(&self) -> BTreeSet<Kind> {
		self.entries.iter().map(|entry| entry.kind).collect()
	}

	/// Whether an app of `kind` is configured.
	#[must_use]
	pub fn has(&self, kind: Kind) -> bool {
		self.entries.iter().any(|entry| entry.kind == kind)
	}

	/// Every app's kind and name, sorted by name.
	#[must_use]
	pub fn names(&self) -> Vec<(Kind, Arc<str>)> {
		self.entries
			.iter()
			.map(|entry| (entry.kind, Arc::clone(&entry.name)))
			.collect()
	}

	/// Every client of the kind `T` is of, sorted by name.
	#[must_use]
	pub fn all<T: AppClient>(&self) -> Vec<Named<T>> {
		self.entries
			.iter()
			.filter(|entry| entry.kind == T::KIND)
			.filter_map(|entry| {
				Some(Named {
					name: Arc::clone(&entry.name),
					client: Arc::clone(&entry.client).downcast::<T>().ok()?,
				})
			})
			.collect()
	}

	/// The client of the app `name`, when it is of the kind `T` is of.
	#[must_use]
	pub fn get<T: AppClient>(&self, name: &str) -> Option<Arc<T>> {
		self.entries
			.iter()
			.find(|entry| &*entry.name == name && entry.kind == T::KIND)
			.and_then(|entry| Arc::clone(&entry.client).downcast::<T>().ok())
	}

	/// The apps of `kinds` alone: what a service that declared them gets.
	#[must_use]
	pub fn only(&self, kinds: &BTreeSet<Kind>) -> Self {
		Self {
			entries: Arc::new(
				self.entries
					.iter()
					.filter(|entry| kinds.contains(&entry.kind))
					.cloned()
					.collect(),
			),
			redactor: Arc::clone(&self.redactor),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	struct FakeSonarr(u8);

	impl AppClient for FakeSonarr {
		const KIND: Kind = Kind::Sonarr;
	}

	struct FakeRadarr;

	impl AppClient for FakeRadarr {
		const KIND: Kind = Kind::Radarr;
	}

	fn apps() -> Apps {
		Apps::new()
			.with("tv", Arc::new(FakeSonarr(1)))
			.with("anime", Arc::new(FakeSonarr(2)))
			.with("movies", Arc::new(FakeRadarr))
	}

	#[test]
	fn every_kind_parses_from_the_word_it_writes() {
		for kind in Kind::ALL {
			assert_eq!(Kind::parse(kind.as_str()), Some(kind));
			assert_eq!(kind.to_string(), kind.as_str());
		}

		assert_eq!(Kind::parse("Sonarr"), None);
		assert_eq!(Kind::parse(""), None);
		assert!(Kind::ALL.is_sorted_by_key(|kind| kind.as_str()));
	}

	#[test]
	fn gives_the_clients_of_a_kind_sorted_by_name() {
		let apps = apps();

		let sonarrs = apps.all::<FakeSonarr>();

		assert_eq!(
			sonarrs
				.iter()
				.map(|named| (&*named.name, named.client.0))
				.collect::<Vec<_>>(),
			[("anime", 2), ("tv", 1)]
		);
		assert_eq!(apps.all::<FakeRadarr>().len(), 1);
		assert_eq!(
			apps.kinds().into_iter().collect::<Vec<_>>(),
			[Kind::Radarr, Kind::Sonarr]
		);
	}

	#[test]
	fn gives_a_client_by_name_only_as_its_own_kind() {
		let apps = apps();

		assert_eq!(apps.get::<FakeSonarr>("tv").map(|client| client.0), Some(1));
		assert!(apps.get::<FakeRadarr>("tv").is_none());
		assert!(apps.get::<FakeSonarr>("nothing").is_none());
	}

	#[test]
	fn two_holders_of_one_app_hold_the_same_client() {
		let apps = apps();
		let narrowed = apps.only(&BTreeSet::from([Kind::Sonarr]));

		let first = apps.get::<FakeSonarr>("tv");
		let second = narrowed.get::<FakeSonarr>("tv");

		assert!(matches!((first, second), (Some(a), Some(b)) if Arc::ptr_eq(&a, &b)));
	}

	#[test]
	fn a_narrowed_set_holds_nothing_of_another_kind() {
		let narrowed = apps().only(&BTreeSet::from([Kind::Sonarr]));

		assert!(narrowed.all::<FakeRadarr>().is_empty());
		assert!(!narrowed.has(Kind::Radarr));
		assert_eq!(narrowed.names().len(), 2);
	}

	#[test]
	fn a_second_app_of_one_name_replaces_the_first() {
		let apps = apps().with("tv", Arc::new(FakeRadarr));

		assert!(apps.get::<FakeSonarr>("tv").is_none());
		assert!(apps.get::<FakeRadarr>("tv").is_some());
		assert_eq!(apps.names().len(), 3);
		assert!(format!("{apps:?}").contains("radarr/tv"));
	}
}
