//! Reading a release search, on a Sonarr that types its rejections and on one that does not,
//! and what the plan makes of a pack whose reach goes past the season searched.

use serde_json::{Value as Json, json};

use crate::reconcile::fleet::{ReleaseItem, ShowRead};
use crate::reconcile::write::{Arr, FleetWrite, PACK_GRAB};
use crate::release::{MIN_SEEDERS, Offer, Rejection, standing};
use crate::titles::{AliasSource, AliasTable, Show};

use super::offers::{capabilities, language_of, offer, offers, rejection};
use super::plan::{Next, collision, decide};

#[test]
fn sonarr_5_types_its_rejections_and_imports_multi_season_packs_itself() {
	let five = capabilities(Arr::Sonarr, Some("5.0.1.100"));
	let four = capabilities(Arr::Sonarr, Some("4.0.15.2941"));
	let radarr = capabilities(Arr::Radarr, Some("6.0.0.0"));

	assert!(five.typed_rejections() && five.native_multi_season());
	assert!(!four.typed_rejections() && !four.native_multi_season());
	assert!(!radarr.native_multi_season());
	assert!(!capabilities(Arr::Sonarr, None).typed_rejections());
}

#[test]
fn a_typed_reason_is_taken_as_it_is_and_unknown_words_are_never_an_acceptance() {
	let five = capabilities(Arr::Sonarr, Some("5.0.0"));
	let typed = json!({ "reason": "QualityNotWanted", "message": "Invented words" });

	assert_eq!(rejection(five, &typed), Rejection::QualityNotWanted);
	assert_eq!(
		rejection(five, &json!("Something no version of any app ever said")),
		Rejection::Other
	);
}

#[test]
fn a_release_is_read_with_its_seeders_episodes_languages_and_indexer() {
	let five = capabilities(Arr::Sonarr, Some("5.0.0"));
	let release = json!({
		"guid": "invented-guid",
		"title": "Example.Show.S02E03.1080p.WEB-DL.x264-EXAMPLE",
		"size": 1_500_000_000_u64,
		"seeders": 12,
		"protocol": "torrent",
		"indexerId": 4,
		"episodeIds": [203],
		"languages": [{ "name": "English" }],
		"rejections": [{ "reason": "QualityNotWanted", "message": "" }],
	});

	let Some((read, meta)) = offer(five, &release) else {
		panic!("the release was not read")
	};

	assert_eq!(read.guid, "invented-guid");
	assert_eq!(meta.indexer_id, 4);
	assert_eq!(read.episodes, vec![203]);
	assert_eq!(read.rejections, vec![Rejection::QualityNotWanted]);
	assert_eq!(read.languages.len(), 1);
	assert!(offer(five, &json!({ "guid": "", "title": "x" })).is_none());
	assert!(language_of("English").is_some());
	assert!(language_of("Invented").is_none());
}

/// A season-one search for one missing episode, offered one season pack the app turns down
/// for being a full season.
fn pack_search(version: &str, episode_ids: &Json, mapped: &Json) -> ReleaseItem {
	ReleaseItem {
		arr: Arr::Sonarr,
		app: "shows".to_owned(),
		item: "series:7".to_owned(),
		scope: "series:7/season:1".to_owned(),
		season: Some(1),
		id: 7,
		title: "Example Show".to_owned(),
		episodes: vec![701],
		original_language: Some("English".to_owned()),
		runtime_minutes: Some(45),
		released_at: None,
		recycle_bin: true,
		version: Some(version.to_owned()),
		releases: vec![json!({
			"guid": "example-pack-1",
			"title": "Example.Show.S01.1080p.WEB-DL.x264-EXAMPLE",
			"size": 4_000_000_000_u64,
			"seeders": 25,
			"protocol": "torrent",
			"indexerId": 1,
			"episodeIds": episode_ids,
			"mappedEpisodeInfo": mapped,
			"languages": [{ "name": "English" }],
			"rejected": true,
			"rejections": [{ "reason": "FullSeason", "message": "Full season pack" }],
		})],
	}
}

fn plan(item: &ReleaseItem) -> Next {
	let capabilities = capabilities(item.arr, item.version.as_deref());
	let (read, meta) = offers(capabilities, &item.releases);
	let mut aliases = AliasTable::new();
	aliases.upsert_show(Show {
		id: 7,
		title: "Example Show".to_owned(),
		years: None,
		last_season: None,
	});
	let shows = [ShowRead {
		app: "shows".to_owned(),
		id: 7,
		title: "Example Show".to_owned(),
		tvdb_id: Some(70_001),
		runtime_minutes: Some(45),
	}];
	decide(
		item,
		&read,
		&meta,
		&standing(&read, MIN_SEEDERS),
		None,
		&aliases,
		&shows,
		capabilities,
		0,
	)
}

#[test]
fn a_pack_carries_every_episode_it_holds_and_one_reaching_past_its_season_is_held() {
	for version in ["5.0.0", "4.0.15.2941"] {
		let in_season = pack_search(
			version,
			&json!([701, 702]),
			&json!([{ "id": 701, "seasonNumber": 1 }, { "id": 702, "seasonNumber": 1 }]),
		);
		let beyond = pack_search(
			version,
			&json!([701, 702, 801]),
			&json!([
				{ "id": 701, "seasonNumber": 1 },
				{ "id": 702, "seasonNumber": 1 },
				{ "id": 801, "seasonNumber": 2 },
			]),
		);
		// The ids name the episode asked for alone; the mapping also places one in season 2
		let mapped_beyond = pack_search(
			version,
			&json!([701]),
			&json!([{ "id": 701, "seasonNumber": 1 }, { "id": 801, "seasonNumber": 2 }]),
		);
		let unplaced = pack_search(
			version,
			&json!([701, 702]),
			&json!([{ "id": 701, "seasonNumber": 1 }]),
		);

		let planned = plan(&in_season);
		let held_beyond = plan(&beyond);
		let held_unplaced = plan(&unplaced);
		let held_mapped_beyond = plan(&mapped_beyond);
		let (read, _) = offers(
			capabilities(Arr::Sonarr, Some(version)),
			&mapped_beyond.releases,
		);

		let Next::Grab(grab) = planned else {
			panic!("{version}: the pack was not planned: {planned:?}")
		};
		assert_eq!(grab.spec, PACK_GRAB, "{version}");
		let FleetWrite::GrabRelease {
			episodes, covers, ..
		} = &grab.write
		else {
			panic!("{version}: not a grab")
		};
		assert_eq!(episodes, &vec![701], "{version}");
		assert_eq!(covers, &vec![701, 702], "{version}");
		assert_eq!(grab.write.touched(), vec![701, 702], "{version}");
		assert!(
			matches!(&held_beyond, Next::Hold(why) if why.contains("season(s) 2")),
			"{version}: {held_beyond:?}"
		);
		assert!(
			matches!(&held_unplaced, Next::Hold(why) if why.contains("not known")),
			"{version}: {held_unplaced:?}"
		);
		assert_eq!(
			read.first().map(Offer::holds),
			Some([701, 801].into_iter().collect()),
			"{version}"
		);
		assert!(
			matches!(&held_mapped_beyond, Next::Hold(why) if why.contains("season(s) 2")),
			"{version}: {held_mapped_beyond:?}"
		);
	}
}

#[test]
fn an_alias_without_a_year_never_settles_a_title_two_series_share() {
	let five = capabilities(Arr::Sonarr, Some("5.0.0"));
	let item = pack_search("5.0.0", &json!([701]), &json!([]));
	let show = |id: i64| ShowRead {
		app: "shows".to_owned(),
		id,
		title: "Example Show".to_owned(),
		tvdb_id: None,
		runtime_minutes: Some(45),
	};
	let shows = [show(7), show(9)];
	let mut aliases = AliasTable::new();
	for id in [7, 9] {
		aliases.upsert_show(Show {
			id,
			title: "Example Show".to_owned(),
			years: None,
			last_season: None,
		});
	}
	assert!(aliases.add_alias(&7, "Example Show Abroad", AliasSource::Owner));
	assert!(aliases.add_alias(&7, "Example Show (2019)", AliasSource::Owner));
	let release = |title: &str| {
		offer(
			five,
			&json!({ "guid": "example-guid", "title": title, "episodeIds": [701] }),
		)
		.map(|(read, _)| read)
	};
	let (Some(undated), Some(dated)) = (
		release("Example.Show.Abroad.S01E01.1080p.WEB-DL.x264-EXAMPLE"),
		release("Example.Show.2019.S01E01.1080p.WEB-DL.x264-EXAMPLE"),
	) else {
		panic!("a release was not read")
	};

	let undated_held = collision(&item, &undated, &shows, &aliases);
	let dated_held = collision(&item, &dated, &shows, &aliases);

	assert!(undated_held.is_some_and(|why| why.contains("same name")));
	assert_eq!(dated_held, None);
}

#[test]
fn a_release_naming_several_seasons_is_held_whatever_it_was_mapped_to() {
	for version in ["5.0.0", "4.0.15.2941"] {
		let mut item = pack_search(
			version,
			&json!([701]),
			&json!([{ "id": 701, "seasonNumber": 1 }]),
		);
		item.releases[0]["title"] = json!("Example.Show.S01.S02.1080p.WEB-DL.x264-EXAMPLE");
		item.releases[0]["rejections"] =
			json!([{ "reason": "MultiSeason", "message": "Multi-season pack" }]);

		let planned = plan(&item);

		assert!(
			matches!(&planned, Next::Hold(why) if why.contains("several seasons")),
			"{version}: {planned:?}"
		);
	}
}
