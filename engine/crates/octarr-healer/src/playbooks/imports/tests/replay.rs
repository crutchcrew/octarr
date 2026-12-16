//! Whole downloads, from the plan to what the arr holds after.

use super::*;

/// Twenty invented titles, in the library's order.
const TITLES: [&str; 20] = [
	"Brass Compass",
	"Night Ferry",
	"The Salt Ledger",
	"Kettle Weather",
	"Orchard Signal",
	"A Lantern for Wren",
	"Tin Parade",
	"Undertow Radio",
	"The Ninth Kiln",
	"Marble Static",
	"Paper Comet",
	"Winter Switchyard",
	"Clockwork Tide",
	"The Velvet Survey",
	"Copper Moth",
	"Harbor Arithmetic",
	"Smoke and Juniper",
	"The Last Tram",
	"Glass Meridian",
	"Quarry Lullaby",
];

/// Episode `number` of season 7.
fn seventh(number: u32) -> TargetEpisode {
	episode(7, number, TITLES[usize::try_from(number).unwrap_or(1) - 1])
}

#[tokio::test]
async fn a_pack_in_production_order_maps_twenty_of_twenty_by_title_and_imports() -> TestResult {
	// The production codes count E11 and E12 the other way round from the library
	let code = |number: u32| match number {
		11 => 12,
		12 => 11,
		other => other,
	};
	let files = (1..=20)
		.map(|number| {
			file(
				&format!(
					"Copperline.Vol.7/Copperline - 7KX{number:02} - {}.mkv",
					TITLES[usize::try_from(code(number)).unwrap_or(1) - 1]
				),
				true,
				None,
			)
		})
		.collect();
	let input = input(
		files,
		(1..=20).map(seventh).collect(),
		"Copperline.S07.1080p.WEB-DL.x264-NOGRP",
		&[20, 20, 20, 20, 20, 20, 20],
		true,
	);
	let download = download(&input, &[]);
	let plan = crate::import::plan(&input);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let outcomes = rig.act(&input, &download).await?;
	let arr = rig.arr.state();
	let row = |code: &str| {
		plan.rows
			.iter()
			.find(|row| row.path.contains(code))
			.map(|row| row.episode_ids.clone())
	};

	assert_eq!(plan.verdict, crate::import::Verdict::Automatic);
	assert_eq!(plan.rows.len(), 20);
	assert_eq!(row("7KX11"), Some(vec![712]));
	assert_eq!(row("7KX12"), Some(vec![711]));
	assert_eq!(results(&outcomes), [OutcomeKind::Succeeded]);
	assert_eq!(arr.imports.len(), 1);
	assert_eq!(arr.imports[0].0.len(), 20);
	assert!((701..=720).all(|episode| arr.episodes.get(&episode).copied().flatten().is_some()));
	assert_eq!(arr.released, []);
	Ok(())
}

#[tokio::test]
async fn an_incomplete_pack_imports_nothing_new_and_releases_the_rest_with_its_data() -> TestResult
{
	let episodes = vec![
		with_file(episode(9, 1, "Rookery")),
		with_file(episode(9, 2, "The Mended Net")),
		episode(9, 3, "Ash Garden"),
		episode(9, 4, "Low Bridge"),
	];
	let files = vec![
		file(
			"Copperline.S09.1080p.WEB-DL/Copperline.S09E01.1080p.WEB-DL.mkv",
			true,
			None,
		),
		file(
			"Copperline.S09.1080p.WEB-DL/Copperline.S09E02.1080p.WEB-DL.mkv",
			true,
			None,
		),
	];
	let input = input(
		files,
		episodes,
		"Copperline.S09.1080p.WEB-DL.x264-NOGRP",
		&[1, 1, 1, 1, 1, 1, 1, 1, 4],
		true,
	);
	let download = download(&input, &[903, 904]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let outcomes = rig.act(&input, &download).await?;
	let arr = rig.arr.state();

	assert_eq!(
		results(&outcomes),
		[
			OutcomeKind::Succeeded,
			OutcomeKind::Succeeded,
			OutcomeKind::Succeeded
		]
	);
	assert_eq!(arr.imports.len(), 0);
	// The row is released with the release blocklisted; the client keeps the data
	assert_eq!(arr.released, [(DOWNLOAD.to_owned(), QUEUE_ROW, true)]);
	assert_eq!(arr.searched, [903, 904]);
	Ok(())
}

#[tokio::test]
async fn a_partly_redundant_volume_imports_what_is_wanted_and_clears_its_row() -> TestResult {
	let episodes = vec![
		with_file(episode(8, 1, "Fen Lights")),
		with_file(episode(8, 2, "A Coat of Rain")),
		episode(8, 3, "The Tallow Clerk"),
		episode(8, 4, "Pilgrim Static"),
	];
	let files = (1..=4)
		.map(|number| {
			file(
				&format!("Copperline.Vol.8/Copperline.S08E{number:02}.1080p.WEB-DL.mkv"),
				true,
				None,
			)
		})
		.collect();
	let input = input(
		files,
		episodes,
		"Copperline.S08.1080p.WEB-DL.x264-NOGRP",
		&[1, 1, 1, 1, 1, 1, 1, 4],
		true,
	);
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let outcomes = rig.act(&input, &download).await?;
	let arr = rig.arr.state();

	assert_eq!(
		results(&outcomes),
		[OutcomeKind::Succeeded, OutcomeKind::Succeeded]
	);
	assert_eq!(arr.imports.len(), 1);
	assert_eq!(
		arr.imports[0]
			.0
			.iter()
			.flat_map(|file| file.episode_ids.clone())
			.collect::<Vec<_>>(),
		[803, 804]
	);
	// Cleared from the queue, not blocklisted, and nothing removed from the client
	assert_eq!(arr.released, [(DOWNLOAD.to_owned(), QUEUE_ROW, false)]);
	assert_eq!(arr.searched, Vec::<i64>::new());
	Ok(())
}

/// A pack whose file names say nothing of their episodes.
fn titleless() -> ImportInput {
	let files = ["amber", "cobalt", "dune", "ember"]
		.iter()
		.map(|name| file(&format!("Copperline.Extras/{name}.mkv"), true, Some(1_380)))
		.collect();

	input(
		files,
		vec![
			episode(4, 1, "Weir"),
			episode(4, 2, "The Hollow Choir"),
			episode(4, 3, "Moss Telegraph"),
			episode(4, 4, "Kite Season"),
		],
		"Copperline.S04.1080p.WEB-DL.x264-NOGRP",
		&[1, 1, 1, 4],
		true,
	)
}

#[tokio::test]
async fn titleless_names_always_wait_for_the_owner_and_never_import() -> TestResult {
	let input = titleless();
	let download = download(&input, &[]);
	let plan = crate::import::plan(&input);
	let observing = Rig::new(state(&input, &download), ImportPolicy::default()).await?;
	let assisting = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let shadowed = observing.act(&input, &download).await?;
	let asked = assisting.act(&input, &download).await?;
	let review = assisting
		.reviews
		.review(&super::super::dispatch::draft(&plan, &input, &download).id())
		.await?;

	assert!(
		matches!(plan.verdict, crate::import::Verdict::Approval(_)),
		"{:?} {:?}",
		plan.verdict,
		plan.rows
	);
	assert!(plan.rows.iter().all(|row| !row.tier.is_automatic()));
	assert_eq!(results(&shadowed), [OutcomeKind::Shadow]);
	assert_eq!(results(&asked), [OutcomeKind::NeedsDecision]);
	assert_eq!(observing.arr.state().imports.len(), 0);
	assert_eq!(assisting.arr.state().imports.len(), 0);
	assert_eq!(
		review.and_then(|review| review.decision),
		asked[0].decision_id
	);
	Ok(())
}

/// A pack of 24, the first `done` of them complete.
fn unfinished(done: u32, finished: bool, existing: u32) -> ImportInput {
	let files = (1..=24)
		.map(|number| {
			file(
				&format!("Copperline.S03.1080p.WEB-DL/Copperline.S03E{number:02}.1080p.WEB-DL.mkv"),
				number <= done,
				None,
			)
		})
		.collect();
	let episodes = (1..=24)
		.map(|number| {
			let one = episode(3, number, "");
			if number <= existing {
				with_file(one)
			} else {
				one
			}
		})
		.collect();

	input(
		files,
		episodes,
		"Copperline.S03.1080p.WEB-DL.x264-NOGRP",
		&[1, 1, 24],
		finished,
	)
}

#[tokio::test]
async fn an_unfinished_pack_imports_its_finished_files_early_then_the_rest() -> TestResult {
	let policy = ImportPolicy {
		early_import: true,
		..ImportPolicy::default()
	};
	let first = unfinished(19, false, 0);
	let download = download(&first, &[]);
	let rig = Rig::in_mode(state(&first, &download), policy, PlaybookMode::Auto).await?;
	// The arr ends the import with an error after it imported every file
	rig.arr.state().imports_report_failure = true;

	let early = rig.act(&first, &download).await?;
	let (imported_early, released_early) = {
		let arr = rig.arr.state();
		(
			(301..=324)
				.filter(|episode| arr.episodes.get(episode).copied().flatten().is_some())
				.count(),
			arr.released.len(),
		)
	};
	rig.arr.state().imports_report_failure = false;
	let rest = unfinished(24, true, 19);
	let late = rig.act(&rest, &download).await?;
	let arr = rig.arr.state();

	assert_eq!(results(&early), [OutcomeKind::Succeeded]);
	assert_eq!(imported_early, 19);
	assert_eq!(released_early, 0);
	assert_eq!(arr.imports[0].0.len(), 19);
	assert_eq!(arr.imports[0].1, octarr_tentacles::sonarr::ImportMode::Copy);
	assert_eq!(arr.imports[1].0.len(), 5);
	assert!((301..=324).all(|episode| arr.episodes.get(&episode).copied().flatten().is_some()));
	assert!(
		early
			.iter()
			.chain(&late)
			.all(|outcome| outcome.result == OutcomeKind::Succeeded)
	);
	Ok(())
}

#[tokio::test]
async fn without_its_switch_an_unfinished_pack_waits() -> TestResult {
	let input = unfinished(19, false, 0);
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let outcomes = rig.act(&input, &download).await?;

	assert_eq!(outcomes, []);
	assert_eq!(rig.arr.state().imports.len(), 0);
	Ok(())
}

#[tokio::test]
async fn a_truncated_file_is_searched_alone_while_the_download_seeds_on() -> TestResult {
	let files = (1..=24)
		.map(|number| {
			// Episode 7 stops after under eight minutes of twenty-three
			let seconds = if number == 7 { 460 } else { 1_380 };
			file(
				&format!("Copperline.S05.1080p.WEB-DL/Copperline.S05E{number:02}.1080p.WEB-DL.mkv"),
				true,
				Some(seconds),
			)
		})
		.collect();
	let input = input(
		files,
		(1..=24).map(|number| episode(5, number, "")).collect(),
		"Copperline.S05.1080p.WEB-DL.x264-NOGRP",
		&[1, 1, 1, 1, 24],
		true,
	);
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;

	let outcomes = rig.act(&input, &download).await?;
	let arr = rig.arr.state();

	assert_eq!(
		results(&outcomes),
		[
			OutcomeKind::Succeeded,
			OutcomeKind::Succeeded,
			OutcomeKind::Succeeded
		]
	);
	assert_eq!(arr.imports[0].0.len(), 23);
	assert!(
		arr.imports[0]
			.0
			.iter()
			.all(|file| !file.episode_ids.contains(&507))
	);
	assert_eq!(arr.released, [(DOWNLOAD.to_owned(), QUEUE_ROW, true)]);
	assert_eq!(arr.searched, [507]);
	Ok(())
}

#[tokio::test]
async fn a_command_that_succeeds_without_the_files_is_a_failure() -> TestResult {
	let input = unfinished(24, true, 0);
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	rig.arr.state().imports_land_nothing = true;

	let outcomes = rig.act(&input, &download).await?;

	assert_eq!(results(&outcomes), [OutcomeKind::Failed]);
	assert_eq!(
		rig.ledger().await?,
		[(super::super::IMPORT.to_owned(), Status::Failed)]
	);
	Ok(())
}

#[tokio::test]
async fn a_file_that_arrived_since_the_plan_is_never_overwritten() -> TestResult {
	let input = unfinished(24, true, 0);
	let download = download(&input, &[]);
	let rig = Rig::in_mode(
		state(&input, &download),
		ImportPolicy::default(),
		PlaybookMode::Auto,
	)
	.await?;
	// Another import gave episode 5 a file between the plan and the call
	rig.arr.state().episodes.insert(305, Some(9_999));

	let outcomes = rig.act(&input, &download).await?;

	assert_eq!(results(&outcomes), [OutcomeKind::Blocked]);
	assert_eq!(rig.arr.state().imports.len(), 0);
	assert_eq!(rig.arr.state().episodes.get(&305), Some(&Some(9_999)));
	Ok(())
}

#[tokio::test]
async fn in_observe_the_whole_plan_is_recorded_and_nothing_is_sent() -> TestResult {
	let incomplete = {
		let mut one = unfinished(24, true, 0);
		one.files.truncate(20);
		one
	};
	let download = download(&incomplete, &[321, 322, 323, 324]);
	let rig = Rig::new(state(&incomplete, &download), ImportPolicy::default()).await?;

	let outcomes = rig.act(&incomplete, &download).await?;
	let again = rig.act(&incomplete, &download).await?;
	let arr = rig.arr.state();

	assert!(
		outcomes
			.iter()
			.all(|outcome| outcome.result == OutcomeKind::Shadow)
	);
	assert_eq!(outcomes.len(), 6);
	// The same plan is not proposed twice
	assert_eq!(again, []);
	assert_eq!(arr.imports.len(), 0);
	assert_eq!(arr.released, []);
	assert_eq!(arr.searched, Vec::<i64>::new());
	Ok(())
}
