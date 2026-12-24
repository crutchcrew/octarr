//! The picture every film and episode is shown by, in the library and in the live TV guide.
//!
//! An item of the library that has none is asked to fetch it again. A programme of the guide has
//! only what the guide's source gave it, and a source that reads the media folders finds no
//! picture when the media server keeps its artwork to itself. The library knows the episode, so
//! the programme gets the cover the library shows it by.

use octarr_core::actions::{Proposal, Target};
use octarr_core::db::DbError;
use octarr_core::log;
use octarr_tentacles::Instant;
use octarr_tentacles::jellyfin::{ITEM_TARGET, Item, ItemKind, Jellyfin, Programme};
use serde_json::json;

use super::job::{Media, Pass, READ, words};
use super::{JELLYFIN_GUIDE_COVERS, JELLYFIN_IMAGES, store};
use crate::outcomes::EmbeddedTitles;

/// How many covers one pass proposes, the guide's first. The kernel's hourly budget is shared by
/// every playbook of the class, and a new guide or library can lack hundreds: the rest wait for
/// the next pass.
const COVERS_PER_PASS: usize = 4;

/// How long a programme's proposal is kept. Each airing is a programme of its own, so the rows
/// would only ever grow; a guide reaches two weeks ahead at the most.
const KEEP_AIRINGS: i64 = 15 * 24 * 60 * 60 * 1000;

/// One look at the guide and the library.
pub(super) async fn run(pass: &mut Pass<'_>, media: Option<&Media>) -> Result<(), DbError> {
	store::forget_proposals(
		pass.context.db(),
		JELLYFIN_GUIDE_COVERS,
		pass.now - KEEP_AIRINGS,
	)
	.await?;

	if let Some(media) = media {
		let left = guide(pass, media, COVERS_PER_PASS).await;
		library(pass, media, left).await;
	}
	Ok(())
}

/// Gives the programmes that lack a picture the cover of their episode, soonest first, `left` of
/// them at the most. Returns how many of those are left.
async fn guide(pass: &mut Pass<'_>, media: &Media, mut left: usize) -> usize {
	let Some(jellyfin) = pass.context.apps().get::<Jellyfin>(&media.name) else {
		return left;
	};
	let programmes = match jellyfin.programmes(Instant::now() + READ).await {
		Ok(programmes) => programmes,
		Err(error) => {
			log::warn(format_args!(
				"healer: the live TV guide was not read: {:?}",
				error.class()
			));
			return left;
		}
	};

	for programme in programmes.iter().filter(|one| !one.has_primary_image()) {
		let key = format!("{}:{}", media.name, programme.id);
		if left == 0 {
			break;
		}
		if !pass.lost_again(JELLYFIN_GUIDE_COVERS, &key) {
			continue;
		}
		let Some(episode) = episode_of(programme, &media.items) else {
			continue;
		};
		let proposal = Proposal::new(
			JELLYFIN_GUIDE_COVERS,
			Target::new(ITEM_TARGET, programme.id.clone()),
			format!("Show {} in the guide by its cover", label(episode)),
		)
		.params(json!({
			"app": media.name,
			"item": programme.id,
			"episode": episode.id,
		}));
		pass.send(key, proposal).await;
		left -= 1;
	}

	left
}

/// Asks for the artwork of the films and episodes that have none, `left` of them at the most.
async fn library(pass: &mut Pass<'_>, media: &Media, mut left: usize) {
	// A refresh could take a title from the file then
	if media.embedded != EmbeddedTitles::Disabled {
		return;
	}

	for item in &media.items {
		// An episode that is not on disk is listed without a path
		let Some(path) = item.path.as_deref().filter(|_| !item.has_primary_image()) else {
			continue;
		};
		let key = format!("{}:{}", media.name, item.id);
		if left == 0 {
			break;
		}
		if !pass.lost_again(JELLYFIN_IMAGES, &key) {
			continue;
		}
		let proposal = Proposal::new(
			JELLYFIN_IMAGES,
			Target::new(ITEM_TARGET, item.id.clone()),
			format!("Fetch the artwork of {} again, nothing else", label(item)),
		)
		.params(json!({
			"app": media.name,
			"item": item.id,
			"name": item.name,
			"path": path,
		}));
		pass.send(key, proposal).await;
		left -= 1;
	}
}

/// What to call an item: an episode by its show and numbers, a film by its name.
fn label(item: &Item) -> String {
	match (
		item.series_name.as_deref(),
		item.parent_index_number,
		item.index_number,
	) {
		(Some(show), Some(season), Some(episode)) => format!("{show} S{season:02}E{episode:02}"),
		_ => item.name.clone().unwrap_or_else(|| item.id.clone()),
	}
}

/// The episode of the library `programme` is an airing of, when it has a cover to give.
///
/// The show and the numbers have to agree, and the title too: two shows can share a name, and a
/// remake then has other episodes under the same numbers. Without a title to compare, or for a
/// file that holds several episodes, whose name a guide writes its own way, the numbers are
/// enough when only one file has them.
fn episode_of<'a>(programme: &Programme, items: &'a [Item]) -> Option<&'a Item> {
	let show = words(programme.name.as_deref()?);
	let (season, number) = (programme.parent_index_number?, programme.index_number?);
	let title = words(programme.episode_title.as_deref().unwrap_or_default());
	if show.is_empty() {
		return None;
	}

	let numbered: Vec<&Item> = items
		.iter()
		.filter(|item| {
			item.kind == ItemKind::Episode
				&& item.path.is_some()
				&& item.parent_index_number == Some(season)
				&& item.index_number.is_some_and(|first| {
					(first..=item.index_number_end.unwrap_or(first)).contains(&number)
				})
				&& item.series_name.as_deref().map(words).as_ref() == Some(&show)
		})
		.collect();
	let titled: Vec<&Item> = numbered
		.iter()
		.copied()
		.filter(|item| {
			!title.is_empty() && item.name.as_deref().map(words).as_ref() == Some(&title)
		})
		.collect();
	let episode = match (titled.as_slice(), numbered.as_slice()) {
		([only], _) => *only,
		([], [only]) if title.is_empty() || only.index_number_end > only.index_number => *only,
		_ => return None,
	};

	episode.has_primary_image().then_some(episode)
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::*;

	type TestResult = Result<(), Box<dyn std::error::Error>>;

	fn episode(id: &str, show: &str, numbers: (i64, i64), title: &str) -> Value {
		json!({
			"Id": id,
			"Type": "Episode",
			"Name": title,
			"SeriesName": show,
			"Path": format!("/media/{id}.mkv"),
			"ParentIndexNumber": numbers.0,
			"IndexNumber": numbers.1,
			"ImageTags": { "Primary": "tag" },
		})
	}

	fn found(programme: Value, episodes: Vec<Value>) -> Result<Option<String>, serde_json::Error> {
		let programme: Programme = serde_json::from_value(programme)?;
		let items: Vec<Item> = serde_json::from_value(Value::Array(episodes))?;

		Ok(episode_of(&programme, &items).map(|item| item.id.clone()))
	}

	fn airing(title: Option<&str>, number: i64) -> Value {
		json!({
			"Id": "p",
			"Name": "Lantern Bay",
			"EpisodeTitle": title,
			"ParentIndexNumber": 1,
			"IndexNumber": number,
		})
	}

	#[test]
	fn an_airing_is_its_shows_episode_whatever_the_punctuation() -> TestResult {
		let library = vec![
			episode("other-show", "Lantern Bay Nights", (1, 2), "The Tide's Out"),
			episode("other-season", "Lantern Bay", (2, 2), "The Tide's Out"),
			episode("it", "Lantern Bay", (1, 2), "The Tide's Out"),
		];

		let it = found(airing(Some("The Tide\u{2019}s Out!"), 2), library)?;

		assert_eq!(it.as_deref(), Some("it"));
		Ok(())
	}

	#[test]
	fn of_two_shows_of_one_name_the_title_tells_which() -> TestResult {
		let library = || {
			vec![
				episode("first", "Lantern Bay", (1, 1), "Fog"),
				episode("remake", "Lantern Bay", (1, 1), "Harbour"),
			]
		};

		assert_eq!(
			found(airing(Some("Harbour"), 1), library())?.as_deref(),
			Some("remake")
		);
		assert_eq!(found(airing(Some("Neither"), 1), library())?, None);
		// Both can call it the same, and then nothing does
		let mut alike = library();
		alike[1]["Name"] = json!("Fog");
		assert_eq!(found(airing(Some("Fog"), 1), alike)?, None);
		assert_eq!(found(airing(None, 1), library())?, None);
		Ok(())
	}

	#[test]
	fn another_title_under_the_same_number_is_another_episode() -> TestResult {
		let library = vec![episode("it", "Lantern Bay", (1, 1), "Fog")];

		assert_eq!(found(airing(Some("Harbour"), 1), library.clone())?, None);
		assert_eq!(found(airing(None, 1), library)?.as_deref(), Some("it"));
		Ok(())
	}

	#[test]
	fn an_airing_of_the_second_half_is_the_file_that_holds_both() -> TestResult {
		let mut double = episode("double", "Lantern Bay", (1, 3), "Fog and Tide");
		double["IndexNumberEnd"] = json!(4);

		let it = found(airing(Some("S01E03-E04 Fog and Tide"), 4), vec![double])?;

		assert_eq!(it.as_deref(), Some("double"));
		Ok(())
	}

	#[test]
	fn an_episode_without_a_cover_or_a_file_gives_none() -> TestResult {
		let mut bare = episode("bare", "Lantern Bay", (1, 1), "Fog");
		bare["ImageTags"] = json!({});
		let mut absent = episode("absent", "Lantern Bay", (1, 1), "Fog");
		absent["Path"] = Value::Null;

		assert_eq!(found(airing(Some("Fog"), 1), vec![bare])?, None);
		assert_eq!(found(airing(Some("Fog"), 1), vec![absent])?, None);
		Ok(())
	}
}
