//! The set of items that Sonarr or Radarr would list as wanted and missing.

use std::collections::BTreeSet;

use super::observation::{Fact, ItemKey, ItemObservation, Schedule};
use super::time::Timestamp;

/// Whether the app that tracks the item would list it as wanted and missing at `now`.
///
/// The two apps go by different rules, and neither is healer's own rule for when an item is
/// due. Each is written out here as its app applies it.
///
/// **An episode**, as Sonarr lists it. All of these must hold:
///
/// 1. `monitored` is known to be true, and so is `series_monitored`;
/// 2. `file` is known to be absent;
/// 3. the air date and the series' runtime are both known, and the air date plus the runtime
///    is at or before `now`. An episode that is still on air is not missing yet.
///
/// Specials are listed like any other episode, so the season is not looked at.
///
/// **A movie**, as Radarr lists it. All of these must hold:
///
/// 1. `monitored` is known to be true;
/// 2. `file` is known to be absent;
/// 3. the year in its metadata is known and above zero.
///
/// No date and no minimum availability enters into it: a movie that is months from its
/// release is in Radarr's list, though for healer it is `not_due`.
///
/// Anything not known keeps the item out. Nothing else is looked at: a release seen early,
/// which makes an item due for healer, means nothing to either app; an item with a queue row
/// or a transfer is still missing until it has a file; and the owner's flags are healer's own.
///
/// The rules were read from the apps' `develop` branches on 2026-12-14, in these files:
///
/// - Sonarr (commit `5c6c271`): `src/Sonarr.Api.V3/Wanted/MissingController.cs`, for the two
///   monitored flags and for specials, and `src/NzbDrone.Core/Tv/EpisodeRepository.cs`, for
///   the file and the air date plus runtime;
/// - Radarr (commit `29ac74d`): `src/Radarr.Api.V3/Wanted/MissingController.cs`, for the
///   monitored flag, and `src/NzbDrone.Core/Movies/MovieRepository.cs`, for the file and the
///   year.
#[must_use]
pub fn is_missing(observation: &ItemObservation, now: Timestamp) -> bool {
	if !observation.monitored.is(true) || !observation.file.is_absent() {
		return false;
	}
	match observation.schedule {
		Schedule::Episode { air_date, runtime } => {
			let over_at = match (air_date, runtime) {
				(Some(air_date), Fact::Known(runtime)) => Some(air_date.saturating_add(runtime)),
				_ => None,
			};
			observation.series_monitored.is(true) && over_at.is_some_and(|over_at| over_at <= now)
		}
		Schedule::Movie { year, .. } => matches!(year, Fact::Known(year) if year > 0),
	}
}

/// The keys of the items that Sonarr or Radarr would list as wanted and missing at `now`.
///
/// An item is in the set exactly when [`is_missing`] holds for it. A later gate compares this
/// set with the apps' own lists and expects them to be equal, so the set is ordered and holds
/// each key once however often it was observed. One pass over the items, then a sort.
#[must_use]
pub fn missing_set<'a, I>(observations: I, now: Timestamp) -> BTreeSet<ItemKey>
where
	I: IntoIterator<Item = &'a ItemObservation>,
{
	observations
		.into_iter()
		.filter(|observation| is_missing(observation, now))
		.map(|observation| observation.key)
		.collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::state::observation::{
		FileObservation, MinimumAvailability, OwnerFlags, QueueObservation,
	};
	use crate::state::testing::{RUNTIME, T0, ago, airing, days, episode, hours, minutes, seconds};

	fn key(episode: u64) -> ItemKey {
		ItemKey::Episode { series: 1, episode }
	}

	/// A monitored movie with no file, due out in thirty days.
	fn unreleased_movie() -> ItemObservation {
		ItemObservation {
			key: ItemKey::Movie { movie: 7 },
			schedule: Schedule::Movie {
				year: Fact::Known(2025),
				minimum_availability: MinimumAvailability::Released,
				in_cinemas: None,
				digital_release: Some(T0.saturating_add(days(30))),
				physical_release: None,
			},
			..episode()
		}
	}

	#[test]
	fn an_episode_is_missing_once_its_broadcast_is_over() {
		let started = |since| ItemObservation {
			schedule: airing(ago(since)),
			..episode()
		};
		let over = RUNTIME;
		let cases = [
			(
				"airs in an hour",
				ItemObservation {
					schedule: airing(T0.saturating_add(hours(1))),
					..episode()
				},
				false,
			),
			("starts this instant", started(seconds(0)), false),
			(
				"half an hour into the broadcast",
				started(minutes(30)),
				false,
			),
			(
				"a second before the end",
				started(over.saturating_sub(seconds(1))),
				false,
			),
			("ends this instant", started(over), true),
			(
				"ended an hour ago",
				started(over.saturating_add(hours(1))),
				true,
			),
		];

		for (label, observation, expected) in cases {
			assert_eq!(is_missing(&observation, T0), expected, "{label}");
		}
	}

	#[test]
	fn an_episode_needs_every_fact_sonarr_reads() {
		let missing = episode();
		let runtime = |runtime| Schedule::Episode {
			air_date: Some(ago(days(10))),
			runtime,
		};
		let cases = [
			("monitored, aired, no file", missing, true),
			(
				"not monitored",
				ItemObservation {
					monitored: Fact::Known(false),
					..missing
				},
				false,
			),
			(
				"monitored not read",
				ItemObservation {
					monitored: Fact::Unknown,
					..missing
				},
				false,
			),
			(
				"series not monitored",
				ItemObservation {
					series_monitored: Fact::Known(false),
					..missing
				},
				false,
			),
			(
				"series not read",
				ItemObservation {
					series_monitored: Fact::Unknown,
					..missing
				},
				false,
			),
			(
				"has a file",
				ItemObservation {
					file: Fact::Known(Some(FileObservation::default())),
					..missing
				},
				false,
			),
			(
				"file not read",
				ItemObservation {
					file: Fact::Unknown,
					..missing
				},
				false,
			),
			(
				"no air date",
				ItemObservation {
					schedule: Schedule::Episode {
						air_date: None,
						runtime: Fact::Known(RUNTIME),
					},
					..missing
				},
				false,
			),
			(
				"runtime not read",
				ItemObservation {
					schedule: runtime(Fact::Unknown),
					..missing
				},
				false,
			),
			(
				"a runtime of zero",
				ItemObservation {
					schedule: runtime(Fact::Known(seconds(0))),
					..missing
				},
				true,
			),
		];

		for (label, observation, expected) in cases {
			assert_eq!(is_missing(&observation, T0), expected, "{label}");
		}
	}

	#[test]
	fn a_movie_is_missing_whatever_its_dates_say() {
		let unreleased = unreleased_movie();
		let year = |year| match unreleased.schedule {
			Schedule::Movie {
				minimum_availability,
				in_cinemas,
				digital_release,
				physical_release,
				..
			} => Schedule::Movie {
				year,
				minimum_availability,
				in_cinemas,
				digital_release,
				physical_release,
			},
			Schedule::Episode { .. } => unreleased.schedule,
		};
		let cases = [
			(
				"monitored, no file, a month from its release",
				unreleased,
				true,
			),
			(
				"no year in its metadata",
				ItemObservation {
					schedule: year(Fact::Known(0)),
					..unreleased
				},
				false,
			),
			(
				"year not read",
				ItemObservation {
					schedule: year(Fact::Unknown),
					..unreleased
				},
				false,
			),
			(
				"not monitored",
				ItemObservation {
					monitored: Fact::Known(false),
					..unreleased
				},
				false,
			),
			(
				"monitored not read",
				ItemObservation {
					monitored: Fact::Unknown,
					..unreleased
				},
				false,
			),
			(
				"has a file",
				ItemObservation {
					file: Fact::Known(Some(FileObservation::default())),
					..unreleased
				},
				false,
			),
			(
				"file not read",
				ItemObservation {
					file: Fact::Unknown,
					..unreleased
				},
				false,
			),
			(
				"a movie has no series to be unmonitored",
				ItemObservation {
					series_monitored: Fact::Known(false),
					..unreleased
				},
				true,
			),
		];

		for (label, observation, expected) in cases {
			assert_eq!(is_missing(&observation, T0), expected, "{label}");
		}
	}

	#[test]
	fn a_release_seen_early_does_not_make_an_unaired_episode_missing() {
		let observation = ItemObservation {
			schedule: airing(T0.saturating_add(hours(48))),
			first_release_seen_at: Some(ago(hours(2))),
			..episode()
		};

		assert!(!is_missing(&observation, T0));
	}

	#[test]
	fn a_download_under_way_and_the_owners_flags_change_nothing() {
		let observation = ItemObservation {
			queue: Fact::Known(Some(QueueObservation::default())),
			owner: OwnerFlags {
				held: true,
				excluded: true,
			},
			..episode()
		};

		assert!(is_missing(&observation, T0));
	}

	#[test]
	fn the_set_holds_each_missing_key_once_in_order() {
		let aired = |id| ItemObservation {
			key: key(id),
			..episode()
		};
		let with_file = ItemObservation {
			key: key(2),
			file: Fact::Known(Some(FileObservation::default())),
			..episode()
		};
		let on_air = ItemObservation {
			key: key(4),
			schedule: airing(ago(minutes(5))),
			..episode()
		};
		let observations = [
			aired(5),
			with_file,
			aired(3),
			on_air,
			unreleased_movie(),
			aired(5),
			aired(1),
		];

		let missing: Vec<ItemKey> = missing_set(&observations, T0).into_iter().collect();

		assert_eq!(
			missing,
			[key(1), key(3), key(5), ItemKey::Movie { movie: 7 }]
		);
	}

	#[test]
	fn no_items_means_an_empty_set() {
		let observations: [ItemObservation; 0] = [];

		assert!(missing_set(&observations, T0).is_empty());
	}
}
