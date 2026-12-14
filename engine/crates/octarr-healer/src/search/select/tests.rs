use super::*;

const SERIES: u64 = 8;

/// An approved release ranked at quality 5, score 0, with 10 seeders.
fn release(guid: &str, episodes: &[u64]) -> Release {
	Release {
		guid: guid.to_owned(),
		indexer: IndexerId(1),
		approved: true,
		quality_rank: 5,
		custom_format_score: 0,
		seeders: Some(10),
		full_season: false,
		episodes: episodes.to_vec(),
	}
}

fn pack(guid: &str) -> Release {
	Release {
		full_season: true,
		..release(guid, &[])
	}
}

fn ranked(base: Release, quality_rank: i32, custom_format_score: i32, seeders: u32) -> Release {
	Release {
		quality_rank,
		custom_format_score,
		seeders: Some(seeders),
		..base
	}
}

fn key(episode: u64) -> ItemKey {
	ItemKey::Episode {
		series: SERIES,
		episode,
	}
}

fn scope(missing: &[u64], aired_episodes: u32) -> SeasonScope<'_> {
	SeasonScope {
		series_id: SERIES,
		season_number: 1,
		missing,
		aired_episodes,
		singles_exhausted: false,
	}
}

/// The episode searches a season selection hands on.
fn fallback_queries(selection: &Selection) -> Vec<SearchQuery> {
	selection.fallback.iter().map(|f| f.query).collect()
}

/// What the season search saw for each episode it hands on.
fn seen(selection: &Selection) -> Vec<(ItemKey, Evidence)> {
	selection.fallback.iter().map(|f| (f.key, f.seen)).collect()
}

fn guids(selection: &Selection) -> Vec<&str> {
	selection
		.grabs
		.iter()
		.map(|grab| grab.guid.as_str())
		.collect()
}

fn policy() -> SelectionPolicy {
	SelectionPolicy::default()
}

#[test]
fn quality_ranks_before_score_and_score_before_seeders() {
	let cases = [
		// The better quality wins over a better score and more seeders.
		(
			ranked(release("a", &[1]), 6, 0, 1),
			ranked(release("b", &[1]), 5, 500, 900),
			"a",
		),
		// With the same quality, the better score wins over more seeders.
		(
			ranked(release("a", &[1]), 5, 10, 1),
			ranked(release("b", &[1]), 5, 0, 900),
			"a",
		),
		// With the same quality and score, more seeders break the tie.
		(
			ranked(release("a", &[1]), 5, 10, 2),
			ranked(release("b", &[1]), 5, 10, 30),
			"b",
		),
		// A full tie falls to the handle, so the order of the results does not matter.
		(
			ranked(release("b", &[1]), 5, 10, 2),
			ranked(release("a", &[1]), 5, 10, 2),
			"a",
		),
	];

	for (first, second, expected) in cases {
		let forwards = select_item(key(1), &[first.clone(), second.clone()], policy());
		let backwards = select_item(key(1), &[second, first], policy());
		assert_eq!(guids(&forwards), [expected]);
		assert_eq!(guids(&backwards), [expected]);
	}
}

#[test]
fn a_release_below_the_seeder_floor_is_never_taken_for_its_rank() {
	let better = ranked(release("better", &[1]), 9, 100, 0);
	let seeded = ranked(release("seeded", &[1]), 4, 0, 3);
	let usenet = Release {
		seeders: None,
		..ranked(release("usenet", &[1]), 3, 0, 0)
	};

	let picked = select_item(key(1), &[better.clone(), seeded], policy());
	let alone = select_item(key(1), std::slice::from_ref(&better), policy());
	let no_count = select_item(key(1), &[better, usenet], policy());

	assert_eq!(guids(&picked), ["seeded"]);
	assert_eq!(
		alone.unresolved,
		[Unresolved {
			key: key(1),
			evidence: Evidence::BelowSeederFloor
		}]
	);
	assert_eq!(guids(&no_count), ["usenet"]);
}

#[test]
fn a_rejected_release_is_never_taken() {
	let rejected = Release {
		approved: false,
		..ranked(release("rejected", &[1]), 9, 900, 900)
	};
	let accepted = ranked(release("accepted", &[1]), 1, 0, 1);

	let picked = select_item(key(1), &[rejected.clone(), accepted], policy());
	let none = select_item(key(1), &[rejected], policy());

	assert_eq!(guids(&picked), ["accepted"]);
	assert_eq!(
		none.unresolved.first().map(|u| u.evidence),
		Some(Evidence::RejectedByProfile)
	);
	assert_eq!(
		Evidence::RejectedByProfile.outcome(),
		Some(SearchOutcome::OnlyRejected)
	);
}

#[test]
fn nothing_found_is_no_release() {
	let none = select_item(ItemKey::Movie { movie: 3 }, &[], policy());

	assert_eq!(
		none.unresolved,
		[Unresolved {
			key: ItemKey::Movie { movie: 3 },
			evidence: Evidence::NoRelease
		}]
	);
	assert_eq!(
		Evidence::NoRelease.outcome(),
		Some(SearchOutcome::NothingFound)
	);
	assert_eq!(none.fallback, Vec::new());
}

#[test]
fn an_episode_search_does_not_grab_a_season_pack() {
	let found = select_item(key(1), &[pack("whole")], policy());

	assert_eq!(found.grabs, Vec::new());
	assert_eq!(
		found.unresolved.first().map(|u| u.evidence),
		Some(Evidence::PackOnly)
	);
}

#[test]
fn a_movie_grab_is_a_movie() {
	let found = select_item(
		ItemKey::Movie { movie: 3 },
		&[release("film", &[])],
		policy(),
	);

	assert_eq!(
		found
			.grabs
			.first()
			.map(|grab| (grab.kind, grab.covers.clone())),
		Some((GrabKind::Movie, vec![ItemKey::Movie { movie: 3 }]))
	);
}

#[test]
fn a_pack_wins_for_a_mostly_wanted_season_at_equal_quality() {
	let missing = [1, 2, 3, 4, 5];
	let singles = [
		ranked(release("s1", &[1]), 5, 50, 90),
		ranked(release("s2", &[2]), 5, 50, 90),
	];
	let same_quality = ranked(pack("pack"), 5, 0, 2);
	let mut results = singles.to_vec();
	results.push(same_quality);

	let selection = select_season(&scope(&missing, 10), &results, policy());

	assert_eq!(guids(&selection), ["pack"]);
	assert_eq!(
		selection
			.grabs
			.first()
			.map(|grab| (grab.kind, grab.covers.len())),
		Some((GrabKind::Pack, 5))
	);
	assert_eq!(selection.fallback, Vec::new());
	assert_eq!(selection.unresolved, Vec::new());
}

#[test]
fn a_pack_of_lower_quality_loses_to_the_singles() {
	let missing = [1, 2, 3, 4];
	let results = [
		ranked(release("s1", &[1]), 6, 0, 5),
		ranked(release("s2", &[2]), 6, 0, 5),
		ranked(pack("pack"), 5, 900, 900),
	];

	let selection = select_season(&scope(&missing, 4), &results, policy());

	assert_eq!(guids(&selection), ["s1", "s2"]);
	assert_eq!(
		fallback_queries(&selection),
		[
			SearchQuery::Episode {
				series_id: SERIES,
				episode_id: 3
			},
			SearchQuery::Episode {
				series_id: SERIES,
				episode_id: 4
			},
		]
	);
	assert_eq!(
		seen(&selection).first(),
		Some(&(key(3), Evidence::PackOnly))
	);
	assert_eq!(selection.unresolved, Vec::new());
}

#[test]
fn under_half_missing_takes_singles_and_searches_the_rest_one_by_one() {
	let missing = [2, 6];
	let results = [ranked(release("s2", &[2]), 5, 0, 5), pack("pack")];

	let selection = select_season(&scope(&missing, 10), &results, policy());

	assert_eq!(guids(&selection), ["s2"]);
	assert_eq!(
		fallback_queries(&selection),
		[SearchQuery::Episode {
			series_id: SERIES,
			episode_id: 6
		}]
	);
}

#[test]
fn a_season_only_out_as_a_pack_is_taken_once_the_singles_are_exhausted() {
	let missing = [6];
	let results = [pack("pack")];
	let first_look = scope(&missing, 10);
	let after_episodes = SeasonScope {
		singles_exhausted: true,
		..first_look
	};

	let before = select_season(&first_look, &results, policy());
	let after = select_season(&after_episodes, &results, policy());

	assert_eq!(before.grabs, Vec::new());
	assert_eq!(before.fallback.len(), 1);
	assert_eq!(after.fallback, Vec::new());
	assert_eq!(guids(&after), ["pack"]);
}

#[test]
fn with_no_single_on_offer_a_pack_is_taken_when_half_is_missing() {
	let missing = [1, 2, 3];

	let selection = select_season(&scope(&missing, 6), &[pack("pack")], policy());

	assert_eq!(guids(&selection), ["pack"]);
}

#[test]
fn a_pack_that_misses_a_wanted_episode_is_not_a_pack_for_this_season() {
	let missing = [1, 2, 3];
	let partial = Release {
		full_season: true,
		..release("partial", &[1, 2])
	};

	let selection = select_season(&scope(&missing, 3), &[partial], policy());

	assert_eq!(selection.grabs, Vec::new());
	assert_eq!(selection.fallback.len(), 3);
}

#[test]
fn the_best_pack_is_the_one_taken() {
	let missing = [1, 2];
	let results = [
		ranked(pack("low"), 4, 900, 900),
		ranked(pack("high"), 6, 0, 1),
		ranked(pack("mid"), 6, -10, 900),
	];

	let selection = select_season(&scope(&missing, 2), &results, policy());

	assert_eq!(guids(&selection), ["high"]);
}

#[test]
fn singles_never_bring_the_same_episode_twice() {
	let missing = [1, 2, 3];
	let results = [
		ranked(release("double", &[1, 2]), 7, 0, 5),
		ranked(release("one", &[1]), 6, 0, 5),
		ranked(release("twothree", &[2, 3]), 6, 0, 5),
	];

	let selection = select_season(&scope(&missing, 10), &results, policy());

	assert_eq!(guids(&selection), ["double"]);
	assert_eq!(seen(&selection), [(key(3), Evidence::Overlapping)]);
}

#[test]
fn leftovers_are_classified_by_what_the_search_saw() {
	let missing = [1, 2, 3, 4];
	let results = [
		Release {
			approved: false,
			..release("rejected", &[1])
		},
		ranked(release("thin", &[2]), 5, 0, 0),
		ranked(release("fine", &[4]), 5, 0, 5),
	];

	let selection = select_season(&scope(&missing, 10), &results, policy());

	assert_eq!(guids(&selection), ["fine"]);
	assert_eq!(
		seen(&selection),
		[
			(key(1), Evidence::RejectedByProfile),
			(key(2), Evidence::BelowSeederFloor),
			(key(3), Evidence::NoRelease),
		]
	);
}

#[test]
fn a_season_with_nothing_missing_selects_nothing() {
	let selection = select_season(&scope(&[], 10), &[pack("pack")], policy());

	assert_eq!(selection, Selection::default());
}

#[test]
fn half_missing_counts_against_the_aired_season() {
	assert!(scope(&[1, 2], 4).half_missing());
	assert!(!scope(&[1], 3).half_missing());
	assert!(scope(&[1, 2, 3], 0).half_missing());
}

#[test]
fn two_singles_sharing_an_unwanted_episode_are_not_both_taken() {
	// Episode 2 has a file already; each single would bring it again.
	let missing = [1, 3];
	let results = [
		ranked(release("onetwo", &[1, 2]), 6, 0, 5),
		ranked(release("twothree", &[2, 3]), 5, 0, 5),
	];

	let selection = select_season(&scope(&missing, 10), &results, policy());

	assert_eq!(guids(&selection), ["onetwo"]);
	assert_eq!(
		selection
			.grabs
			.first()
			.map(|grab| (grab.covers.clone(), grab.holds.clone())),
		Some((vec![key(1)], vec![1, 2]))
	);
	assert_eq!(seen(&selection), [(key(3), Evidence::Overlapping)]);
}

#[test]
fn the_pack_share_counts_each_wanted_episode_once() {
	let repeated = [1, 1];
	let results = [pack("pack")];

	let selection = select_season(&scope(&repeated, 4), &results, policy());

	assert!(!scope(&repeated, 4).half_missing());
	assert_eq!(guids(&selection), Vec::<&str>::new());
}

#[test]
fn the_pack_share_counts_against_every_aired_episode() {
	// One wanted episode in a season of ten aired, however few of them are monitored.
	let missing = [7];

	let selection = select_season(&scope(&missing, 10), &[pack("pack")], policy());

	assert_eq!(guids(&selection), Vec::<&str>::new());
	assert_eq!(fallback_queries(&selection).len(), 1);
}

#[test]
fn a_zero_seeder_floor_still_needs_one_seeder() {
	let lenient = SelectionPolicy { min_seeders: 0 };
	let unseeded = ranked(release("unseeded", &[1]), 9, 0, 0);
	let usenet = Release {
		seeders: None,
		..release("usenet", &[1])
	};

	let torrent = select_item(key(1), std::slice::from_ref(&unseeded), lenient);
	let no_count = select_item(key(1), &[unseeded, usenet], lenient);

	assert_eq!(lenient.floor(), 1);
	assert_eq!(guids(&torrent), Vec::<&str>::new());
	assert_eq!(
		torrent.unresolved.first().map(|u| u.evidence),
		Some(Evidence::BelowSeederFloor)
	);
	assert_eq!(guids(&no_count), ["usenet"]);
}

#[test]
fn a_season_miss_is_a_provisional_fallback_and_not_an_outcome() {
	let missing = [1, 2];
	let results = [ranked(release("s1", &[1]), 5, 0, 5)];

	let selection = select_season(&scope(&missing, 10), &results, policy());

	assert_eq!(selection.unresolved, Vec::new());
	assert_eq!(
		selection.fallback,
		[Fallback {
			query: SearchQuery::Episode {
				series_id: SERIES,
				episode_id: 2
			},
			key: key(2),
			seen: Evidence::NoRelease,
		}]
	);
}

#[test]
fn once_the_episodes_were_searched_a_season_miss_is_final() {
	let missing = [1, 2];
	let exhausted = SeasonScope {
		singles_exhausted: true,
		..scope(&missing, 10)
	};
	let rejected = Release {
		approved: false,
		..release("rejected", &[2])
	};

	let selection = select_season(&exhausted, &[rejected], policy());

	assert_eq!(selection.fallback, Vec::new());
	assert_eq!(
		selection.unresolved,
		[
			Unresolved {
				key: key(1),
				evidence: Evidence::NoRelease
			},
			Unresolved {
				key: key(2),
				evidence: Evidence::RejectedByProfile
			},
		]
	);
}

#[test]
fn a_full_tie_falls_to_the_indexer() {
	let on = |indexer| Release {
		indexer: IndexerId(indexer),
		..release("same", &[1])
	};

	let forwards = select_item(key(1), &[on(4), on(2)], policy());
	let backwards = select_item(key(1), &[on(2), on(4)], policy());

	assert_eq!(
		forwards.grabs.first().map(|grab| grab.indexer),
		Some(IndexerId(2))
	);
	assert_eq!(forwards, backwards);
}
