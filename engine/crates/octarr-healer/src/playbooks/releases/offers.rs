//! A media manager's release search, read into the release engine's [`Offer`]s.
//!
//! On a Sonarr that sends typed rejection reasons the type is taken as it is; on any other the
//! reason's words go through the classifier, which knows each version's wording. A reason
//! neither reads stays [`Rejection::Other`]: never an accepted release.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as Json;

use crate::classify::{App, Facts, Message, Origin, Source, classify};
use crate::release::{
	Capabilities, Offer, Rejection, language_code, title_language_code, typed_rejection,
};
use crate::titles::Language;

use crate::reconcile::write::Arr;

/// What an offer needs beside what the engine reads: the indexer a grab names, and the seasons
/// its episodes are mapped to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OfferMeta {
	pub indexer_id: i64,
	/// Every season the app mapped one of its episodes to, or named for the whole release.
	pub seasons: BTreeSet<i64>,
	/// Whether some episode it holds was mapped with no season: then where it reaches is not
	/// known.
	pub unplaced: bool,
}

const LANGUAGES: [Language; 21] = [
	Language::Chinese,
	Language::Czech,
	Language::Danish,
	Language::Dutch,
	Language::English,
	Language::Finnish,
	Language::French,
	Language::German,
	Language::Hindi,
	Language::Hungarian,
	Language::Italian,
	Language::Japanese,
	Language::Korean,
	Language::Norwegian,
	Language::Polish,
	Language::Portuguese,
	Language::Russian,
	Language::Spanish,
	Language::Swedish,
	Language::Turkish,
	Language::Ukrainian,
];

/// The language a media manager names, as release titles name it.
pub(crate) fn language_of(name: &str) -> Option<Language> {
	let code = language_code(name)?;
	LANGUAGES
		.into_iter()
		.find(|language| title_language_code(*language) == Some(code))
}

/// What the app at `version` can do.
pub(crate) fn capabilities(arr: Arr, version: Option<&str>) -> Capabilities {
	Capabilities {
		app: match arr {
			Arr::Sonarr => App::Sonarr,
			Arr::Radarr => App::Radarr,
		},
		version: version.and_then(|version| version.parse().ok()),
	}
}

/// One rejection as the app wrote it: words, or a typed reason with its words.
pub(crate) fn rejection(capabilities: Capabilities, entry: &Json) -> Rejection {
	let (reason, text) = match entry {
		Json::String(text) => (None, text.as_str()),
		Json::Object(fields) => (
			fields.get("reason").and_then(Json::as_str),
			fields.get("message").and_then(Json::as_str).unwrap_or(""),
		),
		_ => (None, ""),
	};
	if let Some(typed) = reason.and_then(|reason| typed_rejection(capabilities, reason)) {
		return typed;
	}
	let origin = Origin {
		app: capabilities.app,
		version: capabilities.version,
	};
	let mut message = Message::new(Source::ReleaseRejection, text);
	if let Some(reason) = reason {
		message = message.with_reason(reason);
	}
	classify(origin, Facts::default(), &[message])
		.findings
		.iter()
		.find_map(Rejection::from_finding)
		.unwrap_or(Rejection::Other)
}

fn int(release: &Json, key: &str) -> Option<i64> {
	release.get(key).and_then(Json::as_i64)
}

/// One release of a search, or `None` for one without a handle or a title.
pub(crate) fn offer(capabilities: Capabilities, release: &Json) -> Option<(Offer, OfferMeta)> {
	let guid = release.get("guid").and_then(Json::as_str)?;
	let title = release.get("title").and_then(Json::as_str)?;
	if guid.is_empty() || title.is_empty() {
		return None;
	}
	let size = int(release, "size")
		.and_then(|size| u64::try_from(size).ok())
		.unwrap_or(0);
	let mut offer = Offer::new(guid, title, size);
	offer = if release.get("protocol").and_then(Json::as_str) == Some("usenet") {
		offer.unseeded_protocol()
	} else if let Some(seeders) = int(release, "seeders").and_then(|n| u32::try_from(n).ok()) {
		offer.seeded(seeders)
	} else {
		offer
	};
	let listed: Vec<u64> = release
		.get("episodeIds")
		.and_then(Json::as_array)
		.map_or_default(|ids| ids.iter().filter_map(Json::as_u64).collect());
	let mapped: Vec<&Json> = release
		.get("mappedEpisodeInfo")
		.and_then(Json::as_array)
		.map_or_default(|infos| infos.iter().collect());
	// What it holds is every episode either list names: one the app mapped but left off the ids
	// is still fetched with the rest
	let mut seasons_of: BTreeMap<u64, BTreeSet<i64>> = BTreeMap::new();
	let mut episodes: BTreeSet<u64> = listed.into_iter().collect();
	let mut unplaced = false;
	for info in &mapped {
		let Some(id) = info.get("id").and_then(Json::as_u64) else {
			// A mapping with no episode id says nothing of which episode it places
			unplaced = true;
			continue;
		};
		episodes.insert(id);
		if let Some(season) = int(info, "seasonNumber") {
			seasons_of.entry(id).or_default().insert(season);
		}
	}
	// A release the app placed in one season says so for all of it
	let named_season = int(release, "seasonNumber").or_else(|| int(release, "mappedSeasonNumber"));
	let mut seasons: BTreeSet<i64> = seasons_of.values().flatten().copied().collect();
	seasons.extend(named_season);
	// Each episode is placed by its own mapping, or by the season named for the whole release;
	// one placed in two seasons is placed nowhere
	unplaced |= episodes.iter().any(|id| match seasons_of.get(id) {
		Some(placed) => placed.len() > 1,
		None => named_season.is_none(),
	});
	let episodes: Vec<u64> = episodes.into_iter().collect();
	offer = offer.holding(episodes);
	let rank = |key: &str| {
		int(release, key)
			.and_then(|value| i32::try_from(value).ok())
			.unwrap_or(0)
	};
	offer = offer.ranked(rank("qualityWeight"), rank("customFormatScore"));
	let languages: Vec<Language> = release
		.get("languages")
		.and_then(Json::as_array)
		.map_or_default(|languages| {
			languages
				.iter()
				.filter_map(|language| language.get("name").and_then(Json::as_str))
				.filter_map(language_of)
				.collect()
		});
	offer = offer.speaking(languages);
	let rejections: Vec<Rejection> = release
		.get("rejections")
		.and_then(Json::as_array)
		.map_or_default(|entries| {
			entries
				.iter()
				.map(|entry| rejection(capabilities, entry))
				.collect()
		});
	// An app that marks a release rejected without saying why has still turned it down
	let rejected = release.get("rejected").and_then(Json::as_bool) == Some(true);
	offer = if rejections.is_empty() && rejected {
		offer.rejected([Rejection::Other])
	} else {
		offer.rejected(rejections)
	};
	Some((
		offer,
		OfferMeta {
			indexer_id: int(release, "indexerId").unwrap_or(0),
			seasons,
			unplaced,
		},
	))
}

/// Every release of a search that names itself.
pub(crate) fn offers(
	capabilities: Capabilities,
	releases: &[Json],
) -> (Vec<Offer>, Vec<OfferMeta>) {
	releases
		.iter()
		.filter_map(|release| offer(capabilities, release))
		.unzip()
}
