//! Tests of release intelligence. Every show, release and group name here is invented; the
//! shapes of the names are the ones the rules are about.

mod cases;
mod properties;
mod regressions;
mod replay;

use std::collections::BTreeSet;
use std::time::Duration;

use super::*;
use crate::classify::{App, AppVersion};
use crate::state::Timestamp;
use crate::titles::{AliasTable, Language, Show, ShowYears};

const T0: Timestamp = Timestamp::from_unix_seconds(1_800_000_000);
const DAY: Duration = Duration::from_hours(24);

/// English, the language every fixture show was made in.
const EN: [Language; 1] = [Language::English];

/// The show every fixture is for, unless it says otherwise.
const HARBOR: u64 = 1;
/// A show whose title shares words with others.
const MERIDIAN: u64 = 2;

fn days_ago(days: u32) -> Timestamp {
	T0.saturating_sub(DAY * days)
}

fn aliases() -> AliasTable<u64> {
	let mut table = AliasTable::new();
	table.upsert_show(Show {
		id: HARBOR,
		title: "Lantern Harbor".to_owned(),
		years: Some(ShowYears {
			first: 2019,
			last: None,
		}),
		last_season: Some(6),
	});
	table.upsert_show(Show {
		id: MERIDIAN,
		title: "Quiet Meridian".to_owned(),
		years: Some(ShowYears {
			first: 2014,
			last: Some(2020),
		}),
		last_season: Some(5),
	});
	table
}

/// A situation past the wait: dead end at day -20, release at day -30, searches at days -10
/// and -3, episode 301 with no library file, and a recycle bin.
fn waited() -> Situation {
	Situation {
		now: T0,
		dead_end_since: days_ago(20),
		released_at: Some(days_ago(30)),
		rejected_searches: vec![days_ago(10), days_ago(3)],
		fill_now: false,
		runtime_minutes: Some(45),
		episodes: BTreeSet::from([301]),
		library: Vec::new(),
		upgrade_rules: UpgradeRules::default(),
		recycle_bin: true,
		accepted_languages: EN.to_vec(),
		import_scoped: false,
	}
}

fn screened(offers: &[Offer]) -> Vec<Screened<'_>> {
	screen(offers, &HARBOR, &aliases(), &HygienePolicy::default())
}

fn decide(offers: &[Offer], situation: &Situation) -> Decision {
	StopgapPolicy::default().decide(situation, &screened(offers))
}

fn grab(decision: Decision) -> Stopgap {
	match decision {
		Decision::Grab(stopgap) => stopgap,
		other => panic!("expected a stopgap, got {other:?}"),
	}
}

fn file(episode: u64, quality_rank: i32, quality: &str) -> LibraryFile {
	LibraryFile {
		episode,
		quality_rank,
		revision: 1,
		custom_format_score: 0,
		quality: quality.to_owned(),
		path: format!("Season 02/Lantern Harbor - S02E{:02}.mkv", episode % 100),
		failed_file_check: false,
	}
}

fn sonarr(major: Option<u32>) -> Capabilities {
	Capabilities {
		app: App::Sonarr,
		version: major.map(|major| AppVersion::new(major, 0, 0, 0)),
	}
}

fn context<'a>(
	missing: &'a BTreeSet<u64>,
	singles: &'a BTreeSet<u64>,
	library: &'a [LibraryFile],
	major: Option<u32>,
) -> PackContext<'a> {
	PackContext {
		missing,
		covered_by_singles: singles,
		library,
		upgrade_rules: UpgradeRules::default(),
		confidence: Some(Confidence::High),
		capabilities: sonarr(major),
	}
}

/// The same offer, held below the profile's minimum score of zero by an x265 penalty alone.
fn x265_penalised(offer: Offer) -> Offer {
	let rank = offer.quality_rank;
	offer
		.ranked(rank, -500)
		.scored_against(0)
		.formats([FormatScore {
			name: "x265".to_owned(),
			score: -500,
			penalty: Penalty::X265,
		}])
}

const VALIDATED: MapperEvidence = MapperEvidence {
	confident: true,
	counts_agree: true,
};
