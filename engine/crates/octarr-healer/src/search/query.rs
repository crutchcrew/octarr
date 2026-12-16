//! What one search asks an app for.

use crate::state::ItemKey;

/// The scope of one interactive search.
///
/// There is deliberately no variant for a whole series: the apps answer a search with only a
/// series id by fetching every indexer's full feed, which is the storm the pacing exists to
/// prevent. Nor is there a "search all missing" command. Every query names one season, one
/// episode or one movie, so the type itself rules both out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SearchQuery {
	/// Every release of one season of a series, packs and singles alike.
	Season {
		/// The id of the series.
		series_id: u64,
		/// The season number. Season 0 holds the specials.
		season_number: u32,
	},
	/// The releases of one episode.
	Episode {
		/// The id of the series the episode belongs to.
		series_id: u64,
		/// The id of the episode.
		episode_id: u64,
	},
	/// The releases of one movie.
	Movie {
		/// The id of the movie.
		movie_id: u64,
	},
}

impl SearchQuery {
	/// The narrowest query for one item: its episode or its movie.
	#[must_use]
	pub const fn for_item(key: ItemKey) -> Self {
		match key {
			ItemKey::Episode { series, episode } => Self::Episode {
				series_id: series,
				episode_id: episode,
			},
			ItemKey::Movie { movie } => Self::Movie { movie_id: movie },
		}
	}

	/// The series the query is about, `None` for a movie.
	#[must_use]
	pub const fn series_id(self) -> Option<u64> {
		match self {
			Self::Season { series_id, .. } | Self::Episode { series_id, .. } => Some(series_id),
			Self::Movie { .. } => None,
		}
	}

	/// Whether `key` falls inside this query's scope. A season query covers an episode of its
	/// series only when the caller knows the episode's season, so it takes that number too.
	#[must_use]
	pub fn covers(self, key: ItemKey, season_of_key: Option<u32>) -> bool {
		match (self, key) {
			(
				Self::Season {
					series_id,
					season_number,
				},
				ItemKey::Episode { series, .. },
			) => series_id == series && season_of_key == Some(season_number),
			(
				Self::Episode {
					series_id,
					episode_id,
				},
				ItemKey::Episode { series, episode },
			) => series_id == series && episode_id == episode,
			(Self::Movie { movie_id }, ItemKey::Movie { movie }) => movie_id == movie,
			_ => false,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_narrowest_query_names_the_item_itself() {
		let episode = ItemKey::Episode {
			series: 4,
			episode: 40,
		};
		let movie = ItemKey::Movie { movie: 9 };

		assert_eq!(
			SearchQuery::for_item(episode),
			SearchQuery::Episode {
				series_id: 4,
				episode_id: 40
			}
		);
		assert_eq!(
			SearchQuery::for_item(movie),
			SearchQuery::Movie { movie_id: 9 }
		);
		assert_eq!(SearchQuery::for_item(episode).series_id(), Some(4));
		assert_eq!(SearchQuery::for_item(movie).series_id(), None);
	}

	#[test]
	fn a_season_query_covers_only_episodes_of_its_season() {
		let season = SearchQuery::Season {
			series_id: 4,
			season_number: 2,
		};
		let episode = ItemKey::Episode {
			series: 4,
			episode: 40,
		};

		assert!(season.covers(episode, Some(2)));
		assert!(!season.covers(episode, Some(3)));
		assert!(!season.covers(episode, None));
		assert!(!season.covers(ItemKey::Movie { movie: 4 }, Some(2)));
	}
}
