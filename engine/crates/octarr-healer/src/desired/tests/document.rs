//! Reading and validating the document, and its hash.

use super::*;

#[test]
fn reads_every_section() {
	let state = full();

	assert_eq!(state.coverage, Some(Coverage::AsRequested));
	assert_eq!(
		state.prowlarr,
		Some(ProwlarrPolicy {
			min_enabled_indexers: 2,
		})
	);

	let seerr = &state.seerr[&ArrKind::Sonarr];
	assert_eq!(
		seerr[keys::DEFAULT_PROFILE],
		Setting {
			rule: Rule::Equals(text("Crisp HD")),
			enforce: Enforce::Always,
		}
	);
	assert_eq!(
		seerr[keys::ROOT_FOLDER].rule,
		Rule::Equals(text("/srv/library/shows"))
	);
	assert_eq!(
		state.seerr[&ArrKind::Radarr][keys::DEFAULT_PROFILE].enforce,
		Enforce::Report
	);

	let sonarr = &state.arrs[&ArrKind::Sonarr];
	let Some(membership) = &sonarr.membership else {
		panic!("sonarr declares its managed profiles");
	};
	assert_eq!(membership.managed, names(&["Crisp HD", "Crisp UHD"]));
	assert_eq!(membership.default, "Crisp HD");
	assert_eq!(membership.home_for("Archive SD"), Some("Crisp UHD"));
	assert_eq!(membership.home_for("Anything Else"), Some("Crisp HD"));
	assert_eq!(membership.home_for("Crisp UHD"), None);
	assert_eq!(sonarr.settings.len(), 5);
	assert_eq!(
		sonarr.settings[keys::RECYCLE_BIN_CLEANUP_DAYS].rule,
		Rule::Equals(Value::Int(21))
	);
	assert_eq!(
		sonarr.indexer_settings[keys::INDEXER_FAIL_DOWNLOADS].rule,
		Rule::Contains(names(&["potentiallyDangerous", "userDefinedExtensions"]))
	);
	assert_eq!(
		sonarr.assertions[0].must_allow,
		names(&["Bluray-720p", "WEBRip-1080p"])
	);
	assert_eq!(sonarr.assertions[0].min_scores["Trusted Encoder"], 250);

	assert_eq!(state.libraries.len(), 2);
	assert_eq!(
		state.libraries[&Selector::Named("Cartoons".to_owned())]["EnableEmbeddedExtrasTitles"].rule,
		Rule::Equals(Value::Bool(false))
	);
	assert_eq!(
		state.users[&Selector::All]["SubtitleLanguagePreference"].enforce,
		Enforce::IfUnset
	);

	let Some(client) = &state.client else {
		panic!("the client is declared");
	};
	assert_eq!(
		client.interface(),
		Some(&InterfaceRule {
			want: VpnInterface::TUN0,
			enforce: true,
		})
	);
	assert_eq!(
		client.settings()[keys::MAX_ACTIVE_DOWNLOADS].rule,
		Rule::Equals(Value::Int(3))
	);
	assert_eq!(
		client.settings()[keys::EXCLUDED_FILE_NAMES].rule,
		Rule::Contains(names(&["*.bat", "*.cmd", "*.vbs"]))
	);
}

#[test]
fn an_empty_document_declares_nothing() {
	assert_eq!(parse(""), DesiredState::default());
	assert_eq!(parse("# nothing yet\n"), DesiredState::default());
}

#[test]
fn coverage_and_prowlarr_are_validated() {
	assert_eq!(
		parse("[coverage]\ndefault = \"all_aired\"").coverage,
		Some(Coverage::AllAired)
	);
	assert_eq!(
		problems("[coverage]\ndefault = \"everything\""),
		[(
			"coverage.default".to_owned(),
			Problem::NotOneOf {
				allowed: &COVERAGE_VALUES,
				found: "everything".to_owned(),
			}
		)]
	);
	assert_eq!(
		problems("[prowlarr]\nmin_enabled_indexers = -1"),
		[(
			"prowlarr.min_enabled_indexers".to_owned(),
			Problem::OutOfRange {
				min: 0,
				max: 1000,
				found: -1,
			}
		)]
	);
	assert_eq!(
		parse_error("[coverage]\ndefault = \"all_aired\"\nper_show = 1").kind,
		ParseErrorKind::UnknownKey
	);
	assert_eq!(
		parse_error("[prowlarr]\nmin = 1").kind,
		ParseErrorKind::UnknownKey
	);
}

#[test]
fn unknown_keys_are_refused_with_their_line_and_path() {
	let cases = [
		("[schedule]\nnightly = \"x\"", 1, None),
		(
			"[sonarr]\nrecycle_bin = { want = \"/a\", enforce = true }\nrecyle_bin_days = 3",
			3,
			Some("sonarr.recyle_bin_days"),
		),
		(
			"[qbittorrent.preferences]\nlisten_port = { want = 1, enforce = true }",
			2,
			Some("qbittorrent.preferences.listen_port"),
		),
		(
			"[sonarr]\nwebhook = { want = true, enforce = true, note = \"x\" }",
			2,
			Some("sonarr.webhook.note"),
		),
		(
			"[qbittorrent]\nother = 1\npreferences = {}",
			2,
			Some("qbittorrent.other"),
		),
	];
	for (document, line, path) in cases {
		let error = parse_error(document);
		assert_eq!(
			error.kind,
			ParseErrorKind::UnknownKey,
			"{document}: {error}"
		);
		assert_eq!(error.line, Some(line), "{document}: {error}");
		if let Some(path) = path {
			assert_eq!(error.path.as_deref(), Some(path), "{document}: {error}");
		}
	}
	let error = parse_error(
		"[sonarr]\nrecycle_bin = { want = \"/a\", enforce = true }\nrecyle_bin_days = 3",
	);
	assert!(
		error
			.to_string()
			.contains("line 3 (sonarr.recyle_bin_days)"),
		"{error}"
	);
}

#[test]
fn values_of_the_wrong_type_are_refused() {
	let error = parse_error("[sonarr]\nmanaged_profiles = \"Crisp HD\"");
	assert_eq!(error.kind, ParseErrorKind::WrongType);
	assert_eq!(error.path.as_deref(), Some("sonarr.managed_profiles"));

	let error = parse_error("[sonarr]\nwebhook = { want = 1.5, enforce = true }");
	assert_eq!(error.kind, ParseErrorKind::WrongType);

	let error = parse_error("[sonarr]\nwebhook = { want = true, enforce = 1 }");
	assert_eq!(error.kind, ParseErrorKind::WrongType);

	let found =
		violations("[sonarr]\ncompleted_download_handling = { want = \"yes\", enforce = true }");
	assert_eq!(
		found,
		[Violation {
			path: "sonarr.completed_download_handling".to_owned(),
			line: Some(2),
			problem: Problem::WrongType {
				expected: "a boolean",
				found: "a string",
			},
		}]
	);

	let found = problems("[sonarr]\nrecycle_bin_cleanup_days = { want = \"30\", enforce = true }");
	assert!(matches!(
		found[0].1,
		Problem::WrongType {
			expected: "an integer",
			..
		}
	));

	let found = problems("[sonarr]\nrecycle_bin = { want = true, enforce = true }");
	assert!(matches!(
		found[0].1,
		Problem::WrongType {
			expected: "an absolute path",
			..
		}
	));
}

#[test]
fn missing_keys_and_bad_syntax_are_told_apart() {
	assert_eq!(
		parse_error("[sonarr]\nwebhook = { want = true }").kind,
		ParseErrorKind::MissingKey
	);
	let syntax = parse_error("[[profile_assert]");
	assert_eq!(syntax.kind, ParseErrorKind::Syntax);
	assert_eq!(syntax.path, None);
	assert_eq!(
		parse_error("[[sonarr.profile_assert]]\nmust_allow = [\"A\"]").kind,
		ParseErrorKind::MissingKey
	);
	assert!(parse_error("[sonarr\n").to_string().contains("line 1"));
}

#[test]
fn bad_enforce_modes_and_want_shapes_are_refused() {
	let cases = [
		(
			"[sonarr]\nwebhook = { want = true, enforce = \"always\" }",
			Problem::BadEnforce("always".to_owned()),
		),
		(
			"[sonarr]\nindexer_fail_downloads = { want = [\"executables\"], want_contains = [\"executables\"], enforce = true }",
			Problem::WantAndContains,
		),
		("[sonarr]\nwebhook = { enforce = true }", Problem::NoWant),
		(
			"[sonarr]\nrecycle_bin = { want_contains = [\"/a\"], enforce = true }",
			Problem::ContainsNotAList,
		),
		(
			"[qbittorrent.preferences]\nexcluded_file_names = { want_contains = [\"*.bat\"], enforce = \"if_unset\" }",
			Problem::ContainsWithIfUnset,
		),
		(
			"[qbittorrent.preferences]\nexcluded_file_names = { want_contains = [], enforce = true }",
			Problem::Empty,
		),
		(
			"[qbittorrent.preferences]\nexcluded_file_names = { want_contains = [\"\"], enforce = true }",
			Problem::BadEntry(String::new()),
		),
		(
			"[sonarr]\nwebhook = { want = false, enforce = true }",
			Problem::WebhookMustBeTrue,
		),
		(
			"[qbittorrent.preferences]\nmax_active_downloads = { want = 0, enforce = true }",
			Problem::OutOfRange {
				min: 1,
				max: 10_000,
				found: 0,
			},
		),
		(
			"[sonarr]\npropers_and_repacks = { want = \"always\", enforce = true }",
			Problem::NotOneOf {
				allowed: &PROPERS_AND_REPACKS_VALUES,
				found: "always".to_owned(),
			},
		),
		(
			"[sonarr]\nindexer_fail_downloads = { want_contains = [\"everything\"], enforce = true }",
			Problem::NotOneOf {
				allowed: &FAIL_DOWNLOAD_VALUES,
				found: "everything".to_owned(),
			},
		),
	];
	for (document, problem) in cases {
		let found = problems(document);
		assert_eq!(found.len(), 1, "{document}: {found:?}");
		assert_eq!(found[0].1, problem, "{document}");
	}
}

#[test]
fn invalid_paths_are_refused() {
	let cases = [
		("srv/trash", "is not absolute"),
		("", "is not absolute"),
		("~/trash", "is not absolute"),
		("/", "is the root of the filesystem"),
		("/srv/", "ends with a slash"),
		("/srv//trash", "has an empty segment"),
		("/srv/../etc", "has a `.` or `..` segment"),
		("/srv/./trash", "has a `.` or `..` segment"),
		("/srv/\ntrash", "holds control characters"),
		("/srv/ trash", "has a segment with a space at either end"),
	];
	for (path, reason) in cases {
		let document = format!("[radarr]\nrecycle_bin = {{ want = {path:?}, enforce = true }}");
		assert_eq!(
			problems(&document),
			[(
				"radarr.recycle_bin".to_owned(),
				Problem::BadPath {
					path: path.to_owned(),
					reason,
				}
			)],
			"{path:?}"
		);
	}

	let found =
		problems("[seerr.sonarr]\nroot_folder = { want = \"library/shows\", enforce = true }");
	assert_eq!(found[0].0, "seerr.sonarr.root_folder");
}

#[test]
fn conflicting_profile_rules_are_refused() {
	let cases = [
		(
			"[sonarr]\nmanaged_profiles = [\"A\"]\ndefault_profile = \"B\"",
			"sonarr.default_profile",
			Problem::DefaultNotManaged("B".to_owned()),
		),
		(
			"[sonarr]\nmanaged_profiles = [\"A\"]",
			"sonarr.default_profile",
			Problem::ManagedWithoutDefault,
		),
		(
			"[sonarr]\ndefault_profile = \"A\"",
			"sonarr.managed_profiles",
			Problem::MembershipWithoutManaged,
		),
		(
			"[sonarr]\nmanaged_profiles = []\nrehome = { \"Old\" = \"A\" }",
			"sonarr.managed_profiles",
			Problem::MembershipWithoutManaged,
		),
		(
			"[sonarr]\nmanaged_profiles = [\"A\", \"B\"]\ndefault_profile = \"A\"\nrehome = { \"B\" = \"A\" }",
			"sonarr.rehome.B",
			Problem::RehomeSourceManaged("B".to_owned()),
		),
		(
			"[sonarr]\nmanaged_profiles = [\"A\"]\ndefault_profile = \"A\"\nrehome = { \"Old Set\" = \"Older\" }",
			"sonarr.rehome.\"Old Set\"",
			Problem::RehomeTargetNotManaged("Older".to_owned()),
		),
		(
			"[sonarr]\nmanaged_profiles = [\"A\", \"A\"]\ndefault_profile = \"A\"",
			"sonarr.managed_profiles",
			Problem::Duplicate("A".to_owned()),
		),
		(
			"[sonarr]\nmanaged_profiles = [\" A\"]\ndefault_profile = \" A\"",
			"sonarr.managed_profiles",
			Problem::BadName(" A".to_owned()),
		),
		(
			"[sonarr]\nmanaged_profiles = [\"A\"]\ndefault_profile = \"A\"\n[seerr.sonarr]\ndefault_profile = { want = \"Old\", enforce = true }",
			"seerr.sonarr.default_profile",
			Problem::RequestProfileNotManaged("Old".to_owned()),
		),
		(
			"[[radarr.profile_assert]]\nprofile = \"A\"\nmust_allow = [\"X\"]\n[[radarr.profile_assert]]\nprofile = \"A\"\nmust_allow = [\"Y\"]",
			"radarr.profile_assert[1]",
			Problem::Duplicate("A".to_owned()),
		),
		(
			"[[radarr.profile_assert]]\nprofile = \"A\"",
			"radarr.profile_assert[0]",
			Problem::Empty,
		),
	];
	for (document, path, problem) in cases {
		let found = problems(document);
		assert!(
			found.contains(&(path.to_owned(), problem.clone())),
			"{document}: expected {path}: {problem}, got {found:?}"
		);
	}
}

#[test]
fn violations_carry_the_line_of_their_key() {
	let found = violations(
		"[radarr]\nmanaged_profiles = [\"A\"]\ndefault_profile = \"A\"\n\n[[radarr.profile_assert]]\nprofile = \"A\"\nmust_allow = [\"X\"]\n\n[[radarr.profile_assert]]\nprofile = \"A\"\nmust_allow = [\"Y\"]\n\n[jellyfin.user.\"*\"]\nPlayDefaultAudioTrack = { want = \"yes\", enforce = true }",
	);
	let located: Vec<(&str, Option<usize>)> = found
		.iter()
		.map(|violation| (violation.path.as_str(), violation.line))
		.collect();
	assert_eq!(
		located,
		[
			("radarr.profile_assert[1]", Some(9)),
			("jellyfin.user.\"*\".PlayDefaultAudioTrack", Some(14)),
		]
	);
	assert!(
		found[1]
			.to_string()
			.starts_with("jellyfin.user.\"*\".PlayDefaultAudioTrack (line 14): ")
	);
}

#[test]
fn jellyfin_options_outside_the_allow_list_are_report_only() {
	let found =
		problems("[jellyfin.library.\"*\"]\nEnableTrickplay = { want = true, enforce = true }");
	assert_eq!(
		found[0].1,
		Problem::NotEnforceable("EnableTrickplay".to_owned())
	);

	let found = problems(
		"[jellyfin.user.\"*\"]\nDisplayMissingEpisodes = { want = true, enforce = \"if_unset\" }",
	);
	assert_eq!(
		found[0].1,
		Problem::NotEnforceable("DisplayMissingEpisodes".to_owned())
	);

	let state =
		parse("[jellyfin.library.\"*\"]\nEnableTrickplay = { want = true, enforce = false }");
	assert_eq!(
		state.libraries[&Selector::All]["EnableTrickplay"].enforce,
		Enforce::Report
	);

	let found =
		problems("[jellyfin.library.\"*\"]\n\"Enable-Thing\" = { want = true, enforce = false }");
	assert_eq!(found[0].1, Problem::BadName("Enable-Thing".to_owned()));

	let found = problems(
		"[jellyfin.library.\" \"]\nEnableRealtimeMonitor = { want = true, enforce = false }",
	);
	assert_eq!(found[0].1, Problem::BadName(" ".to_owned()));
}

#[test]
fn writable_jellyfin_options_are_held_to_their_schema() {
	let cases = [
		(
			"[jellyfin.user.\"*\"]\nPlayDefaultAudioTrack = { want = \"false\", enforce = true }",
			Problem::WrongType {
				expected: "a boolean",
				found: "a string",
			},
		),
		(
			"[jellyfin.user.\"*\"]\nSubtitleLanguagePreference = { want = \"German\", enforce = \"if_unset\" }",
			Problem::NotALanguage("German".to_owned()),
		),
		(
			"[jellyfin.user.\"*\"]\nSubtitleLanguagePreference = { want = 7, enforce = false }",
			Problem::WrongType {
				expected: "a string",
				found: "an integer",
			},
		),
		(
			"[jellyfin.user.\"*\"]\nSubtitleMode = { want = \"Sometimes\", enforce = true }",
			Problem::NotOneOf {
				allowed: &SUBTITLE_MODE_VALUES,
				found: "Sometimes".to_owned(),
			},
		),
		(
			"[jellyfin.library.\"*\"]\nAllowEmbeddedSubtitles = { want = \"AllowSome\", enforce = false }",
			Problem::NotOneOf {
				allowed: &EMBEDDED_SUBTITLE_VALUES,
				found: "AllowSome".to_owned(),
			},
		),
		(
			"[jellyfin.library.\"*\"]\nEnableRealtimeMonitor = { want = 0, enforce = true }",
			Problem::WrongType {
				expected: "a boolean",
				found: "an integer",
			},
		),
	];
	for (document, problem) in cases {
		let found = problems(document);
		assert_eq!(found.len(), 1, "{document}: {found:?}");
		assert_eq!(found[0].1, problem, "{document}");
	}

	let state = parse(
		"[jellyfin.user.\"*\"]\nSubtitleLanguagePreference = { want = \"\", enforce = false }",
	);
	assert_eq!(
		state.users[&Selector::All]["SubtitleLanguagePreference"].rule,
		Rule::Equals(text(""))
	);
}

#[test]
fn every_problem_is_reported_at_once() {
	let found = violations(
		r#"
		[sonarr]
		recycle_bin = { want = "relative", enforce = true }
		webhook = { want = false, enforce = true }
		[qbittorrent.preferences]
		current_network_interface = { want = "eth0", enforce = true }
		max_active_downloads = { want = -1, enforce = true }
		"#,
	);
	let paths: Vec<&str> = found
		.iter()
		.map(|violation| violation.path.as_str())
		.collect();
	assert_eq!(
		paths,
		[
			"sonarr.recycle_bin",
			"sonarr.webhook",
			"qbittorrent.preferences.current_network_interface",
			"qbittorrent.preferences.max_active_downloads",
		]
	);
	let lines: Vec<Option<usize>> = found.iter().map(|violation| violation.line).collect();
	assert_eq!(lines, [Some(3), Some(4), Some(6), Some(7)]);

	let message = DesiredError::Invalid(found).to_string();
	assert!(
		message.starts_with("the desired state has 4 problem(s)"),
		"{message}"
	);
	assert!(
		message.contains("\"eth0\" is not the VPN tunnel interface"),
		"{message}"
	);
}

#[test]
fn the_hash_is_stable_and_hex() {
	let hash = full().hash();
	assert_eq!(hash, full().hash());
	assert_eq!(hash.to_string().len(), 64);
	assert!(
		hash.to_string()
			.bytes()
			.all(|byte| byte.is_ascii_hexdigit())
	);
	assert_eq!(hash.short().len(), 12);
	assert!(hash.to_string().starts_with(&hash.short()));
	assert_eq!(hash.as_bytes().len(), 32);
}

#[test]
fn the_hash_ignores_how_the_document_is_written() {
	let compact = parse(
		r#"
		qbittorrent.preferences.excluded_file_names = { want_contains = ["*.vbs", "*.bat", "*.bat"], enforce = true }
		qbittorrent.preferences.max_active_downloads = { enforce = true, want = 3 }
		sonarr.indexer_fail_downloads = { want = ["userDefinedExtensions", "executables"], enforce = true }
		"#,
	);
	let spread = parse(
		r#"
		# Comments do not count
		[sonarr]
		indexer_fail_downloads = { want = ["executables", "userDefinedExtensions"], enforce = true }

		[qbittorrent.preferences]
		max_active_downloads = { want = 3, enforce = true }
		excluded_file_names = { want_contains = ["*.bat", "*.vbs"], enforce = true }
		"#,
	);
	assert_eq!(compact.hash(), spread.hash());
	assert_eq!(compact.canonical(), spread.canonical());
}

#[test]
fn the_hash_changes_with_any_rule() {
	let base = full().hash();
	let changes = [
		(
			"max_active_downloads = { want = 3, enforce = true }",
			"max_active_downloads = { want = 4, enforce = true }",
		),
		(
			"max_active_downloads = { want = 3, enforce = true }",
			"max_active_downloads = { want = 3, enforce = false }",
		),
		("\"*.vbs\"]", "\"*.vbs\", \"*.ps1\"]"),
		(
			"enforce = \"if_unset\" }\nRemember",
			"enforce = false }\nRemember",
		),
		(
			"[jellyfin.library.\"Cartoons\"]",
			"[jellyfin.library.\"Anime\"]",
		),
		("\"Trusted Encoder\" = 250", "\"Trusted Encoder\" = 251"),
		(
			"rehome = { \"Archive SD\" = \"Crisp UHD\" }",
			"rehome = { \"Archive SD\" = \"Crisp HD\" }",
		),
		("default = \"as_requested\"", "default = \"all_aired\""),
		("min_enabled_indexers = 2", "min_enabled_indexers = 3"),
		(
			"current_network_interface = { want = \"tun0\", enforce = true }",
			"current_network_interface = { want = \"tun0\", enforce = false }",
		),
	];
	for (from, to) in changes {
		assert!(FULL.contains(from), "{from}");
		let edited = parse(&FULL.replacen(from, to, 1));
		assert_ne!(edited.hash(), base, "{from} → {to}");
	}
}

#[test]
fn canonical_text_cannot_be_forged_by_names() {
	// Names holding the encoding's own separators still give different forms
	let left =
		parse("[jellyfin.library.\"a;b\"]\nEnableTrickplay = { want = \"x\", enforce = false }");
	let right =
		parse("[jellyfin.library.\"a\"]\nEnableTrickplay = { want = \"x\", enforce = false }");
	assert_ne!(left.hash(), right.hash());
}
