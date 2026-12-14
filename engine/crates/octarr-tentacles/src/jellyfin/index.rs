//! The items of one library, with the lookups Jellyfin does not have.
//!
//! Jellyfin can filter items by whether they have an id at a provider, and not by the id. It
//! cannot filter by path at all. So a lookup by either is a walk of the whole library, and the
//! index built from that walk answers every lookup after it.

use std::collections::HashMap;

use super::models::Item;
use crate::paging::Paged;

/// The items of one library, of the kinds that were asked for, as one walk of the library read
/// them, indexed by id, by path and by provider id.
///
/// The index is as good as the walk it was built from: see [`LibraryItems::shift_seen`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryItems {
	paged: Paged<Item>,
	by_id: HashMap<String, usize>,
	by_path: HashMap<String, Vec<usize>>,
	by_provider: HashMap<(String, String), Vec<usize>>,
}

impl LibraryItems {
	pub(super) fn new(paged: Paged<Item>) -> Self {
		let mut by_id = HashMap::new();
		let mut by_path: HashMap<String, Vec<usize>> = HashMap::new();
		let mut by_provider: HashMap<(String, String), Vec<usize>> = HashMap::new();

		for (at, item) in paged.records.iter().enumerate() {
			by_id.insert(normal_id(&item.id), at);

			if let Some(path) = &item.path {
				by_path.entry(path.clone()).or_default().push(at);
			}

			for (provider, id) in &item.provider_ids {
				by_provider
					.entry((provider.to_ascii_lowercase(), id.clone()))
					.or_default()
					.push(at);
			}
		}

		Self {
			paged,
			by_id,
			by_path,
			by_provider,
		}
	}

	/// Every item, oldest first by the date Jellyfin first saw it.
	#[must_use]
	pub fn items(&self) -> &[Item] {
		&self.paged.records
	}

	/// Whether the walk saw the library change under it, as [`Paged::shift_seen`] tells: an item
	/// may then be missing. `false` is not proof that none is. A caller that would act on an
	/// item not being in Jellyfin reads again first.
	#[must_use]
	pub const fn shift_seen(&self) -> bool {
		self.paged.shift_seen
	}

	/// How many walks the read took.
	#[must_use]
	pub const fn walks(&self) -> u32 {
		self.paged.walks
	}

	/// The item with this id, written with or without hyphens.
	#[must_use]
	pub fn by_id(&self, id: &str) -> Option<&Item> {
		self.by_id
			.get(&normal_id(id))
			.and_then(|&at| self.paged.records.get(at))
	}

	/// The items at `path`, compared letter for letter with the path as Jellyfin sees it. Sonarr
	/// or Radarr can see the same file under another path: mapping one to the other is the
	/// caller's part. Most often one item or none. A file that holds two episodes is two items.
	pub fn by_path(&self, path: &str) -> impl Iterator<Item = &Item> {
		self.at(self.by_path.get(path))
	}

	/// The items whose id at `provider` is `id`: `("tmdb", "603")`. The provider's name is
	/// compared without its case and the id letter for letter.
	///
	/// TMDB numbers movies and shows apart, so in a library that holds both, one number can
	/// name one of each: look at [`Item::kind`]. An episode carries its own ids, not its
	/// show's.
	pub fn by_provider_id(&self, provider: &str, id: &str) -> impl Iterator<Item = &Item> {
		let key = (provider.to_ascii_lowercase(), id.to_owned());

		self.at(self.by_provider.get(&key))
	}

	fn at(&self, places: Option<&Vec<usize>>) -> impl Iterator<Item = &Item> {
		places
			.into_iter()
			.flatten()
			.filter_map(|&at| self.paged.records.get(at))
	}
}

/// An id as the index keys it: without hyphens and in lower case, which is how Jellyfin writes
/// one.
fn normal_id(id: &str) -> String {
	id.chars()
		.filter(|letter| *letter != '-')
		.map(|letter| letter.to_ascii_lowercase())
		.collect()
}
