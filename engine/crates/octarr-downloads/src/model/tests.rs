//! The list's query, sort and pages, on rows made here.

use super::*;

fn row(client: &str, id: &str, name: &str, state: DownloadState) -> TransferRow {
	TransferRow {
		client: client.to_owned(),
		client_kind: Kind::QBittorrent,
		id: id.to_owned(),
		name: name.to_owned(),
		state,
		raw_state: state.as_str().to_owned(),
		progress: 0.5,
		size: 100,
		downloaded: 50,
		uploaded: 0,
		download_speed: 0,
		upload_speed: 0,
		eta_seconds: None,
		seeds: None,
		peers: None,
		ratio: None,
		category: None,
		save_path: None,
		added_at: None,
		completed_at: None,
		private: None,
		queue_position: None,
		forced: None,
	}
}

fn query(pairs: &[(&str, &str)]) -> ListQuery {
	let mut raw = RawQuery::default();

	for (key, value) in pairs {
		let value = Some((*value).to_owned());

		match *key {
			"state" => raw.state = value,
			"client" => raw.client = value,
			"q" => raw.q = value,
			"reference" => raw.reference = value,
			"sort" => raw.sort = value,
			"dir" => raw.dir = value,
			"page" => raw.page = value,
			"per" => raw.per = value,
			_ => {}
		}
	}

	ListQuery::from(raw)
}

#[test]
fn a_query_it_cannot_read_falls_back_to_the_defaults() {
	let read = query(&[
		("state", "sleeping"),
		("sort", "colour"),
		("dir", "sideways"),
		("page", "-3"),
		("per", "100000"),
		("q", "   "),
	]);

	assert_eq!(
		read,
		ListQuery {
			reference: None,
			state: None,
			client: None,
			search: None,
			sort: SortKey::Name,
			dir: SortDirection::Asc,
			page: 1,
			per_page: MAX_PER_PAGE,
		}
	);
}

#[test]
fn the_list_filters_searches_sorts_and_pages() {
	let mut rows = vec![
		row("b", "1", "Gamma", DownloadState::Seeding),
		row("a", "1", "alpha", DownloadState::Downloading),
		row("a", "2", "Beta", DownloadState::Downloading),
		row("b", "2", "Delta", DownloadState::Error),
	];
	if let Some(first) = rows.first_mut() {
		first.size = 500;
		first.category = Some("Example Category".to_owned());
	}

	let by_name = page(query(&[]), &rows, Vec::new(), None);
	let downloading = page(query(&[("state", "downloading")]), &rows, Vec::new(), None);
	let in_b = page(
		query(&[("client", "b"), ("sort", "size"), ("dir", "desc")]),
		&rows,
		Vec::new(),
		None,
	);
	let searched = page(query(&[("q", "example CATEGORY")]), &rows, Vec::new(), None);
	let second_page = page(
		query(&[("per", "3"), ("page", "9")]),
		&rows,
		Vec::new(),
		None,
	);

	let names = |answer: &TransfersAnswer| -> Vec<String> {
		answer
			.transfers
			.iter()
			.map(|row| row.name.clone())
			.collect()
	};
	assert_eq!(names(&by_name), ["alpha", "Beta", "Delta", "Gamma"]);
	assert_eq!(names(&downloading), ["alpha", "Beta"]);
	// The state filter leaves the counts of every state, for the filters' own numbers
	assert_eq!(downloading.counts.len(), 3);
	assert_eq!(downloading.total, 4);
	assert_eq!(downloading.matched, 2);
	assert_eq!(names(&in_b), ["Gamma", "Delta"]);
	assert_eq!(names(&searched), ["Gamma"]);
	assert_eq!((second_page.query.page, second_page.pages), (2, 2));
	assert_eq!(names(&second_page), ["Gamma"]);
}

#[test]
fn transfers_count_by_state_in_one_order() {
	let rows = [
		row("a", "1", "One", DownloadState::Seeding),
		row("a", "2", "Two", DownloadState::Downloading),
		row("a", "3", "Three", DownloadState::Seeding),
	];

	assert_eq!(
		counts(&rows),
		vec![
			StateCount {
				state: DownloadState::Downloading,
				count: 1
			},
			StateCount {
				state: DownloadState::Seeding,
				count: 2
			},
		]
	);
}

#[test]
fn a_client_that_was_not_reached_is_unreachable_and_one_that_refused_is_degraded() {
	let status = ClientStatus {
		client: octarr_tentacles::health::TentacleId::new(Kind::Transmission, "example"),
		reachable: true,
		error: None,
		version: Some("1".to_owned()),
		download_speed: Some(10),
		upload_speed: Some(1),
		download_limit: None,
		upload_limit: None,
		alternative_speeds: Some(false),
		free_space: None,
		listen_port: Some(51413),
		bound_interface: None,
		connectability: None,
	};
	let rows = [row("example", "1", "One", DownloadState::Seeding)];

	let fine = ClientPanel::new(
		"example",
		Kind::Transmission,
		Some(&status),
		Some(Ok(&rows)),
		None,
	);
	let refused = ClientPanel::new(
		"example",
		Kind::Transmission,
		Some(&status),
		Some(Err(&Error::Auth { code: 401 })),
		None,
	);
	let silent = ClientPanel::new(
		"example",
		Kind::Transmission,
		Some(&status),
		Some(Err(&Error::Timeout)),
		None,
	);
	let unasked = ClientPanel::new("example", Kind::Transmission, None, None, None);

	assert_eq!((fine.health, fine.transfers), (ClientHealth::Ok, Some(1)));
	assert_eq!(refused.health, ClientHealth::Degraded);
	assert_eq!(
		refused.problem.as_deref(),
		Some("It refused octarr's credential (401).")
	);
	assert_eq!(silent.health, ClientHealth::Unreachable);
	assert_eq!(silent.transfers, None);
	// Not asked yet is neither good nor bad news
	assert_eq!(unasked.health, ClientHealth::Unknown);
	assert_eq!((unasked.problem, unasked.version), (None, None));
}

#[test]
fn names_sort_as_a_person_reads_them() {
	let mut names = ["Part 10", "part 2", "Part 1", "Part 02b", "Part", "Other"];

	names.sort_by(|a, b| natural(a, b));

	assert_eq!(
		names,
		["Other", "Part", "Part 1", "part 2", "Part 02b", "Part 10"]
	);
}
