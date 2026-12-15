//! Drift findings and the plan built from them.

use crate::cause::Cause;
use crate::diagnose::ActionClass;

use super::*;

/// Only the profile rules, so findings about settings stay out of the way.
const PROFILES: &str = r#"
[sonarr]
managed_profiles = ["Crisp HD", "Crisp UHD"]
default_profile = "Crisp HD"
rehome = { "Archive SD" = "Crisp UHD" }
recycle_bin = { want = "/srv/library/.trash", enforce = false }

[[sonarr.profile_assert]]
profile = "Crisp HD"
must_allow = ["Bluray-720p", "WEBRip-1080p"]
min_scores = { "Trusted Encoder" = 250 }
"#;

fn find<'a>(report: &'a DriftReport, subject: &Subject, key: &str) -> &'a Finding {
	let found = report
		.findings
		.iter()
		.find(|finding| &finding.subject == subject && finding.key == key);
	match found {
		Some(finding) => finding,
		None => panic!("no finding for {subject} › {key} in {report:#?}"),
	}
}

fn no_finding(report: &DriftReport, subject: &Subject, key: &str) -> bool {
	!report
		.findings
		.iter()
		.any(|finding| &finding.subject == subject && finding.key == key)
}

fn sonarr(settings: Fields) -> LiveState {
	LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings,
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	}
}

fn client(settings: Fields) -> LiveState {
	LiveState {
		client: Some(ClientLive {
			interface: Some("tun0".to_owned()),
			settings,
		}),
		..LiveState::default()
	}
}

fn profile(name: &str, allowed: &[&str], scores: &[(&str, i64)]) -> ProfileLive {
	ProfileLive {
		name: name.to_owned(),
		allowed: names(allowed),
		scores: scores
			.iter()
			.map(|(format, score)| ((*format).to_owned(), *score))
			.collect(),
	}
}

fn compliant_sonarr() -> Fields {
	fields(&[
		(keys::COMPLETED_DOWNLOAD_HANDLING, Value::Bool(false)),
		(keys::RECYCLE_BIN, text("/srv/library/.trash")),
		(keys::RECYCLE_BIN_CLEANUP_DAYS, Value::Int(21)),
		(keys::PROPERS_AND_REPACKS, text("doNotUpgrade")),
		(keys::WEBHOOK, Value::Bool(true)),
	])
}

#[test]
fn an_enforced_setting_is_corrected_with_its_old_value_kept() {
	let desired = full();
	let live = sonarr(fields(&[(
		keys::PROPERS_AND_REPACKS,
		text("preferAndUpgrade"),
	)]));

	let report = evaluate(&desired, &live);

	let finding = find(
		&report,
		&Subject::Arr(ArrKind::Sonarr),
		keys::PROPERS_AND_REPACKS,
	);
	assert_eq!(finding.cause, Cause::RepackBypass);
	assert_eq!(finding.before, Some(text("preferAndUpgrade")));
	assert_eq!(finding.after, Some(text("doNotUpgrade")));
	assert_eq!(
		finding.remedy,
		Remedy::Enforce(Action {
			class: ActionClass::A1,
			write: Write::Set {
				subject: Subject::Arr(ArrKind::Sonarr),
				key: keys::PROPERS_AND_REPACKS.to_owned(),
				value: text("doNotUpgrade"),
			},
		})
	);
	assert_eq!(
		finding.diff(),
		r#"sonarr › propers_and_repacks: "preferAndUpgrade" → "doNotUpgrade""#
	);
	assert!(finding.to_string().starts_with("[F-D9] "));
	assert!(finding.to_string().ends_with("(enforced, A1)"));
}

#[test]
fn a_report_only_setting_holds_the_exact_fix_and_no_action() {
	let desired = full();
	let mut settings = compliant_sonarr();
	settings.insert(
		keys::COMPLETED_DOWNLOAD_HANDLING.to_owned(),
		Value::Bool(true),
	);

	let report = evaluate(&desired, &sonarr(settings));

	assert_eq!(report.findings.len(), 1, "{report:#?}");
	assert_eq!(report.actions().count(), 0);
	let finding = &report.findings[0];
	assert_eq!(finding.cause, Cause::SettingDrift);
	assert_eq!(
		finding.remedy,
		Remedy::Recommend(Write::Set {
			subject: Subject::Arr(ArrKind::Sonarr),
			key: keys::COMPLETED_DOWNLOAD_HANDLING.to_owned(),
			value: Value::Bool(false),
		})
	);
	assert!(finding.to_string().ends_with("(report only)"));
}

#[test]
fn a_compliant_app_has_no_findings() {
	assert_eq!(
		evaluate(&full(), &sonarr(compliant_sonarr())),
		DriftReport::default()
	);
}

#[test]
fn an_app_that_was_not_read_is_not_judged() {
	assert_eq!(
		evaluate(&full(), &LiveState::default()),
		DriftReport::default()
	);
}

#[test]
fn a_missing_recycle_bin_is_reported_until_set() {
	let desired = full();

	let report = evaluate(&desired, &sonarr(Fields::new()));

	let finding = find(&report, &Subject::Arr(ArrKind::Sonarr), keys::RECYCLE_BIN);
	assert_eq!(finding.cause, Cause::PermanentDelete);
	assert_eq!(finding.before, None);
	assert_eq!(finding.after, Some(text("/srv/library/.trash")));
	assert!(matches!(
		finding.remedy,
		Remedy::Recommend(Write::Set { .. })
	));
	assert_eq!(
		finding.diff(),
		r#"sonarr › recycle_bin: (unset) → "/srv/library/.trash""#
	);

	// Enforced in the other media manager, an empty bin is set
	let live = LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Radarr,
			ArrLive {
				settings: fields(&[(keys::RECYCLE_BIN, text(""))]),
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	};
	let report = evaluate(&desired, &live);
	let finding = find(&report, &Subject::Arr(ArrKind::Radarr), keys::RECYCLE_BIN);
	assert!(matches!(finding.remedy, Remedy::Enforce(_)));
}

#[test]
fn an_undeclared_missing_recycle_bin_still_escalates() {
	let desired = parse("[sonarr]\nwebhook = { want = true, enforce = true }");
	let live = sonarr(fields(&[(keys::WEBHOOK, Value::Bool(true))]));

	let report = evaluate(&desired, &live);

	let finding = find(&report, &Subject::Arr(ArrKind::Sonarr), keys::RECYCLE_BIN);
	assert_eq!(finding.cause, Cause::PermanentDelete);
	assert_eq!(finding.remedy, Remedy::Escalate(Escalation::NoRecycleBin));

	let live = sonarr(fields(&[
		(keys::WEBHOOK, Value::Bool(true)),
		(keys::RECYCLE_BIN, text("/somewhere")),
	]));
	assert_eq!(evaluate(&desired, &live).findings.len(), 0);
}

#[test]
fn a_missing_webhook_is_registered() {
	let desired = full();
	for live_value in [None, Some(Value::Bool(false))] {
		let mut settings = compliant_sonarr();
		settings.remove(keys::WEBHOOK);
		if let Some(value) = live_value {
			settings.insert(keys::WEBHOOK.to_owned(), value);
		}

		let report = evaluate(&desired, &sonarr(settings));

		let finding = find(&report, &Subject::Arr(ArrKind::Sonarr), keys::WEBHOOK);
		assert_eq!(finding.cause, Cause::WebhooksSilent);
		assert_eq!(
			finding.remedy,
			Remedy::Enforce(Action {
				class: ActionClass::A1,
				write: Write::RegisterWebhook(ArrKind::Sonarr),
			})
		);
	}
}

#[test]
fn if_unset_fills_only_what_is_unset() {
	let desired = full();
	let live = LiveState {
		jellyfin: Some(JellyfinLive {
			libraries: BTreeMap::new(),
			users: BTreeMap::from([
				("ada".to_owned(), Fields::new()),
				(
					"blake".to_owned(),
					fields(&[
						("SubtitleLanguagePreference", text("")),
						("RememberSubtitleSelections", Value::Bool(false)),
					]),
				),
				(
					"casey".to_owned(),
					fields(&[
						("SubtitleLanguagePreference", text("spa")),
						("RememberSubtitleSelections", Value::Bool(true)),
					]),
				),
			]),
		}),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	// No preference: both are set
	let ada = Subject::User("ada".to_owned());
	let language = find(&report, &ada, "SubtitleLanguagePreference");
	assert_eq!(language.after, Some(text("deu")));
	assert!(matches!(language.remedy, Remedy::Enforce(_)));
	assert_eq!(language.cause, Cause::WrongDefaultAudio);
	assert_eq!(
		find(&report, &ada, "RememberSubtitleSelections").after,
		Some(Value::Bool(true))
	);

	// An empty language is unset; a switch someone turned off is a choice
	let blake = Subject::User("blake".to_owned());
	assert_eq!(
		find(&report, &blake, "SubtitleLanguagePreference").before,
		Some(text(""))
	);
	assert!(no_finding(&report, &blake, "RememberSubtitleSelections"));

	// Chosen explicitly: left alone
	let casey = Subject::User("casey".to_owned());
	assert!(no_finding(&report, &casey, "SubtitleLanguagePreference"));
	assert!(no_finding(&report, &casey, "RememberSubtitleSelections"));
}

#[test]
fn want_contains_adds_only_what_is_missing() {
	let desired = full();
	let live = client(fields(&[
		(keys::MAX_ACTIVE_DOWNLOADS, Value::Int(3)),
		(keys::DONT_COUNT_SLOW_TORRENTS, Value::Bool(false)),
		(
			keys::EXCLUDED_FILE_NAMES,
			list(&["*.iso", "*.bat", "sample*"]),
		),
	]));

	let report = evaluate(&desired, &live);

	assert_eq!(report.findings.len(), 1, "{report:#?}");
	let finding = &report.findings[0];
	assert_eq!(finding.before, Some(list(&["*.iso", "*.bat", "sample*"])));
	// The client's own entries stay, in their order; the missing ones follow
	assert_eq!(
		finding.after,
		Some(list(&["*.iso", "*.bat", "sample*", "*.cmd", "*.vbs"]))
	);
	assert!(matches!(finding.remedy, Remedy::Enforce(_)));
}

#[test]
fn want_contains_is_satisfied_by_a_superset() {
	let desired = full();
	let live = client(fields(&[
		(keys::MAX_ACTIVE_DOWNLOADS, Value::Int(3)),
		(keys::DONT_COUNT_SLOW_TORRENTS, Value::Bool(false)),
		(
			keys::EXCLUDED_FILE_NAMES,
			list(&["*.vbs", "*.cmd", "*.jar", "*.bat"]),
		),
	]));

	assert_eq!(evaluate(&desired, &live).findings.len(), 0);

	// With nothing set, the wanted entries are the whole list
	let live = client(fields(&[
		(keys::MAX_ACTIVE_DOWNLOADS, Value::Int(3)),
		(keys::DONT_COUNT_SLOW_TORRENTS, Value::Bool(false)),
	]));
	let report = evaluate(&desired, &live);
	assert_eq!(
		report.findings[0].after,
		Some(list(&["*.bat", "*.cmd", "*.vbs"]))
	);
}

#[test]
fn an_exact_list_compares_as_a_set() {
	let desired = parse(
		"[sonarr]\nindexer_fail_downloads = { want = [\"executables\", \"userDefinedExtensions\"], enforce = true }\nrecycle_bin = { want = \"/r\", enforce = false }",
	);
	let indexer = |id: u64, value: Value| IndexerLive {
		id,
		name: format!("Indexer {id}"),
		settings: fields(&[(keys::INDEXER_FAIL_DOWNLOADS, value)]),
	};
	let live = LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings: fields(&[(keys::RECYCLE_BIN, text("/r"))]),
				indexers: vec![
					indexer(1, list(&["userDefinedExtensions", "executables"])),
					indexer(2, list(&["executables"])),
					indexer(
						3,
						list(&[
							"executables",
							"potentiallyDangerous",
							"userDefinedExtensions",
						]),
					),
				],
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	let ids: Vec<&Subject> = report
		.findings
		.iter()
		.map(|finding| &finding.subject)
		.collect();
	assert_eq!(
		ids,
		[
			&Subject::Indexer {
				arr: ArrKind::Sonarr,
				id: 2,
				name: "Indexer 2".to_owned(),
			},
			&Subject::Indexer {
				arr: ArrKind::Sonarr,
				id: 3,
				name: "Indexer 3".to_owned(),
			},
		]
	);
}

#[test]
fn per_indexer_want_contains_keeps_extra_reasons() {
	let desired = full();
	let live = LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings: compliant_sonarr(),
				indexers: vec![IndexerLive {
					id: 7,
					name: "Public".to_owned(),
					settings: fields(&[(keys::INDEXER_FAIL_DOWNLOADS, list(&["executables"]))]),
				}],
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	let subject = Subject::Indexer {
		arr: ArrKind::Sonarr,
		id: 7,
		name: "Public".to_owned(),
	};
	let finding = find(&report, &subject, keys::INDEXER_FAIL_DOWNLOADS);
	assert_eq!(
		finding.after,
		Some(list(&[
			"executables",
			"potentiallyDangerous",
			"userDefinedExtensions"
		]))
	);
}

#[test]
fn a_value_of_an_unexpected_type_is_escalated_never_written() {
	let desired = full();
	let live = client(fields(&[
		(keys::MAX_ACTIVE_DOWNLOADS, text("3")),
		(keys::DONT_COUNT_SLOW_TORRENTS, Value::Bool(false)),
		(keys::EXCLUDED_FILE_NAMES, text("*.bat")),
	]));

	let report = evaluate(&desired, &live);

	assert_eq!(report.findings.len(), 2);
	assert_eq!(report.writes().count(), 0);
	assert!(report.findings.iter().all(|finding| matches!(
		finding.remedy,
		Remedy::Escalate(Escalation::UnexpectedShape { .. })
	)));
}

#[test]
fn a_declared_value_outside_the_schema_is_never_planned() {
	// Built in code, around the document's validation
	let mut desired = DesiredState::default();
	desired.users.insert(
		Selector::All,
		BTreeMap::from([
			(
				"PlayDefaultAudioTrack".to_owned(),
				Setting {
					rule: Rule::Equals(text("yes")),
					enforce: Enforce::Always,
				},
			),
			(
				"SubtitleMode".to_owned(),
				Setting {
					rule: Rule::Equals(text("Sometimes")),
					enforce: Enforce::Always,
				},
			),
			(
				"DisplayMissingEpisodes".to_owned(),
				Setting {
					rule: Rule::Equals(Value::Bool(true)),
					enforce: Enforce::Always,
				},
			),
		]),
	);
	let live = LiveState {
		jellyfin: Some(JellyfinLive {
			libraries: BTreeMap::new(),
			users: BTreeMap::from([("ada".to_owned(), Fields::new())]),
		}),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	let ada = Subject::User("ada".to_owned());
	assert!(matches!(
		find(&report, &ada, "PlayDefaultAudioTrack").remedy,
		Remedy::Escalate(Escalation::InvalidDeclaration(Problem::WrongType { .. }))
	));
	assert!(matches!(
		find(&report, &ada, "SubtitleMode").remedy,
		Remedy::Escalate(Escalation::InvalidDeclaration(Problem::NotOneOf { .. }))
	));
	// A preference with no schema is only ever recommended
	assert!(matches!(
		find(&report, &ada, "DisplayMissingEpisodes").remedy,
		Remedy::Recommend(_)
	));
	assert_eq!(report.actions().count(), 0);
}

#[test]
fn jellyfin_libraries_take_the_named_block_over_the_wildcard() {
	let desired = full();
	let live = LiveState {
		jellyfin: Some(JellyfinLive {
			libraries: BTreeMap::from([
				(
					"Films".to_owned(),
					fields(&[
						("EnableEmbeddedExtrasTitles", Value::Bool(false)),
						("EnableRealtimeMonitor", Value::Bool(true)),
						("AllowEmbeddedSubtitles", text("AllowAll")),
					]),
				),
				(
					"Cartoons".to_owned(),
					fields(&[
						("EnableEmbeddedExtrasTitles", Value::Bool(false)),
						("EnableRealtimeMonitor", Value::Bool(true)),
						("AllowEmbeddedSubtitles", text("AllowText")),
					]),
				),
			]),
			users: BTreeMap::new(),
		}),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	let films = Subject::Library("Films".to_owned());
	let extras = find(&report, &films, "EnableEmbeddedExtrasTitles");
	assert_eq!(extras.cause, Cause::LibraryOptionsDrift);
	assert!(matches!(extras.remedy, Remedy::Enforce(_)));
	assert!(matches!(
		find(&report, &films, "AllowEmbeddedSubtitles").remedy,
		Remedy::Recommend(_)
	));
	assert!(no_finding(
		&report,
		&Subject::Library("Cartoons".to_owned()),
		"EnableEmbeddedExtrasTitles"
	));
	assert_eq!(report.findings.len(), 2);
}

#[test]
fn items_on_unmanaged_profiles_are_rehomed() {
	let desired = parse(PROFILES);
	let live = LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings: fields(&[(keys::RECYCLE_BIN, text("/srv/library/.trash"))]),
				profiles: Some(vec![
					profile(
						"Crisp HD",
						&["Bluray-720p", "WEBRip-1080p"],
						&[("Trusted Encoder", 250)],
					),
					profile("Crisp UHD", &[], &[]),
					profile("Archive SD", &[], &[]),
					profile("Old Mix", &[], &[]),
					profile("Unused", &[], &[]),
				]),
				members: vec![
					Member {
						kind: MemberKind::Series,
						id: 1,
						profile: "Crisp HD".to_owned(),
					},
					Member {
						kind: MemberKind::Series,
						id: 2,
						profile: "Archive SD".to_owned(),
					},
					Member {
						kind: MemberKind::ImportList,
						id: 3,
						profile: "Old Mix".to_owned(),
					},
				],
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	let moves: Vec<&Write> = report.actions().map(|action| &action.write).collect();
	assert_eq!(
		moves,
		[
			&Write::MoveToProfile {
				arr: ArrKind::Sonarr,
				kind: MemberKind::Series,
				id: 2,
				profile: "Crisp UHD".to_owned(),
			},
			&Write::MoveToProfile {
				arr: ArrKind::Sonarr,
				kind: MemberKind::ImportList,
				id: 3,
				profile: "Crisp HD".to_owned(),
			},
		]
	);
	let rehomed = find(
		&report,
		&Subject::Member {
			arr: ArrKind::Sonarr,
			kind: MemberKind::Series,
			id: 2,
		},
		keys::QUALITY_PROFILE,
	);
	assert_eq!(rehomed.cause, Cause::UnmanagedProfile);
	assert_eq!(
		rehomed.diff(),
		r#"sonarr series 2 › quality_profile: "Archive SD" → "Crisp UHD""#
	);

	// A profile nothing is on is offered for deletion, never deleted
	let unused = find(
		&report,
		&Subject::Profile {
			arr: ArrKind::Sonarr,
			name: "Unused".to_owned(),
		},
		"profile",
	);
	assert_eq!(
		unused.remedy,
		Remedy::Recommend(Write::DeleteProfile {
			arr: ArrKind::Sonarr,
			name: "Unused".to_owned(),
		})
	);
	assert_eq!(report.findings.len(), 3, "{report:#?}");
}

#[test]
fn nothing_moves_onto_a_profile_that_is_not_there() {
	let desired = parse(PROFILES);
	let live = LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings: fields(&[(keys::RECYCLE_BIN, text("/srv/library/.trash"))]),
				profiles: Some(vec![profile("Archive SD", &[], &[])]),
				members: vec![Member {
					kind: MemberKind::Series,
					id: 9,
					profile: "Archive SD".to_owned(),
				}],
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	assert_eq!(report.actions().count(), 0);
	let missing: Vec<&Escalation> = report
		.findings
		.iter()
		.filter_map(|finding| match &finding.remedy {
			Remedy::Escalate(escalation) => Some(escalation),
			_ => None,
		})
		.collect();
	// The asserted profile fails its assertion; the one only managed is reported missing
	assert_eq!(missing.len(), 2, "{missing:?}");
	assert!(matches!(
		missing[0],
		Escalation::ProfileNotApplied(ProfileFailure {
			reason: FailureReason::ProfileMissing,
			..
		})
	));
	assert_eq!(
		missing[1],
		&Escalation::ProfileMissing("Crisp UHD".to_owned())
	);
}

#[test]
fn profiles_that_were_not_read_are_not_judged() {
	let desired = parse(PROFILES);
	let live = sonarr(fields(&[(keys::RECYCLE_BIN, text("/srv/library/.trash"))]));
	assert_eq!(evaluate(&desired, &live).findings.len(), 0);
}

fn lacking_profile() -> LiveState {
	LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings: fields(&[(keys::RECYCLE_BIN, text("/srv/library/.trash"))]),
				profiles: Some(vec![
					profile("Crisp HD", &["Bluray-720p"], &[("Trusted Encoder", 90)]),
					profile("Crisp UHD", &[], &[]),
				]),
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	}
}

#[test]
fn a_profile_that_lacks_its_assertions_escalates_with_its_details() {
	let desired = parse(PROFILES);

	let report = evaluate(&desired, &lacking_profile());

	let finding = find(
		&report,
		&Subject::Profile {
			arr: ArrKind::Sonarr,
			name: "Crisp HD".to_owned(),
		},
		"profile_assert",
	);
	assert_eq!(finding.cause, Cause::ProfileNotApplied);
	assert_eq!(
		finding.remedy,
		Remedy::Escalate(Escalation::ProfileNotApplied(ProfileFailure {
			arr: ArrKind::Sonarr,
			profile: "Crisp HD".to_owned(),
			reason: FailureReason::Lacking,
			missing_qualities: names(&["WEBRip-1080p"]),
			low_scores: vec![LowScore {
				format: "Trusted Encoder".to_owned(),
				have: Some(90),
				min: 250,
			}],
			command: None,
		}))
	);
	let message = finding.to_string();
	assert!(message.contains("not allowed: WEBRip-1080p"), "{message}");
	assert!(message.contains("scores 90, needs 250"), "{message}");
	assert!(
		message.ends_with("apply the profile definitions again)"),
		"{message}"
	);
	assert_eq!(report.writes().count(), 0);
}

#[test]
fn the_configured_sync_command_is_rendered_into_the_escalation() {
	let desired = parse(PROFILES);
	let context = Context {
		sync_command: Some("profile-sync --app {app} --only \"{profile}\"".to_owned()),
	};

	let report = evaluate_with(&desired, &lacking_profile(), &context);

	let failure = report
		.findings
		.iter()
		.find_map(|finding| match &finding.remedy {
			Remedy::Escalate(Escalation::ProfileNotApplied(failure)) => Some(failure),
			_ => None,
		});
	let Some(failure) = failure else {
		panic!("the profile escalates: {report:#?}");
	};
	assert_eq!(
		failure.command.as_deref(),
		Some("profile-sync --app sonarr --only \"Crisp HD\"")
	);
	let message = Escalation::ProfileNotApplied(failure.clone()).to_string();
	assert!(
		message.ends_with("run `profile-sync --app sonarr --only \"Crisp HD\"`"),
		"{message}"
	);
}

#[test]
fn a_missing_asserted_profile_escalates_with_its_details_and_command() {
	let desired = parse(PROFILES);
	let context = Context {
		sync_command: Some("profile-sync --app {app} --only \"{profile}\"".to_owned()),
	};
	let live = LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings: fields(&[(keys::RECYCLE_BIN, text("/srv/library/.trash"))]),
				profiles: Some(vec![profile("Crisp UHD", &[], &[])]),
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	};

	let report = evaluate_with(&desired, &live, &context);

	let subject = Subject::Profile {
		arr: ArrKind::Sonarr,
		name: "Crisp HD".to_owned(),
	};
	let finding = find(&report, &subject, "profile_assert");
	assert_eq!(finding.cause, Cause::ProfileNotApplied);
	assert_eq!(
		finding.remedy,
		Remedy::Escalate(Escalation::ProfileNotApplied(ProfileFailure {
			arr: ArrKind::Sonarr,
			profile: "Crisp HD".to_owned(),
			reason: FailureReason::ProfileMissing,
			missing_qualities: names(&["Bluray-720p", "WEBRip-1080p"]),
			low_scores: vec![LowScore {
				format: "Trusted Encoder".to_owned(),
				have: None,
				min: 250,
			}],
			command: Some("profile-sync --app sonarr --only \"Crisp HD\"".to_owned()),
		}))
	);
	let message = finding.to_string();
	assert!(message.contains("\"Crisp HD\" does not exist"), "{message}");
	assert!(
		message.ends_with("run `profile-sync --app sonarr --only \"Crisp HD\"`)"),
		"{message}"
	);
	// It is told once, not also as a bare missing profile
	assert!(no_finding(&report, &subject, "profile"));
}

fn seerr_live(profiles: Option<Vec<ProfileLive>>, root_folders: Option<Vec<String>>) -> LiveState {
	LiveState {
		seerr: BTreeMap::from([(
			ArrKind::Sonarr,
			fields(&[
				(keys::DEFAULT_SERVER, text("Shows")),
				(keys::DEFAULT_PROFILE, text("Archive SD")),
				(keys::ROOT_FOLDER, text("/srv/old")),
			]),
		)]),
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings: compliant_sonarr(),
				profiles,
				root_folders,
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	}
}

fn full_profiles() -> Vec<ProfileLive> {
	vec![
		profile(
			"Crisp HD",
			&["Bluray-720p", "WEBRip-1080p"],
			&[("Trusted Encoder", 250)],
		),
		profile("Crisp UHD", &[], &[]),
	]
}

#[test]
fn request_defaults_are_set_when_the_media_manager_has_their_targets() {
	let desired = full();
	let live = seerr_live(
		Some(full_profiles()),
		Some(vec!["/srv/library/shows".to_owned()]),
	);

	let report = evaluate(&desired, &live);

	let sonarr = Subject::Seerr(ArrKind::Sonarr);
	let profile = find(&report, &sonarr, keys::DEFAULT_PROFILE);
	assert_eq!(profile.cause, Cause::RequestDefaults);
	assert_eq!(profile.after, Some(text("Crisp HD")));
	assert!(matches!(profile.remedy, Remedy::Enforce(_)));
	assert!(matches!(
		find(&report, &sonarr, keys::ROOT_FOLDER).remedy,
		Remedy::Enforce(_)
	));
	assert!(no_finding(&report, &sonarr, keys::DEFAULT_SERVER));
}

#[test]
fn request_defaults_whose_targets_are_missing_or_unread_escalate() {
	let desired = full();
	let sonarr = Subject::Seerr(ArrKind::Sonarr);

	// Not read: nothing can be checked, so nothing is written
	let report = evaluate(&desired, &seerr_live(None, None));
	assert_eq!(
		find(&report, &sonarr, keys::DEFAULT_PROFILE).remedy,
		Remedy::Escalate(Escalation::InventoryUnavailable {
			arr: ArrKind::Sonarr,
			what: "quality profiles",
		})
	);
	assert_eq!(
		find(&report, &sonarr, keys::ROOT_FOLDER).remedy,
		Remedy::Escalate(Escalation::InventoryUnavailable {
			arr: ArrKind::Sonarr,
			what: "root folders",
		})
	);

	// Read, and known to lack them, an empty folder list included
	let report = evaluate(&desired, &seerr_live(Some(Vec::new()), Some(Vec::new())));
	assert_eq!(
		find(&report, &sonarr, keys::DEFAULT_PROFILE).remedy,
		Remedy::Escalate(Escalation::ProfileMissing("Crisp HD".to_owned()))
	);
	assert_eq!(
		find(&report, &sonarr, keys::ROOT_FOLDER).remedy,
		Remedy::Escalate(Escalation::UnknownRootFolder(
			"/srv/library/shows".to_owned()
		))
	);
	assert!(report.writes().all(|write| !matches!(
		write,
		Write::Set {
			subject: Subject::Seerr(_),
			..
		}
	)));

	// The media manager not read at all
	let live = LiveState {
		seerr: BTreeMap::from([(
			ArrKind::Sonarr,
			fields(&[(keys::ROOT_FOLDER, text("/srv/old"))]),
		)]),
		..LiveState::default()
	};
	let report = evaluate(&desired, &live);
	assert!(matches!(
		find(&report, &sonarr, keys::ROOT_FOLDER).remedy,
		Remedy::Escalate(Escalation::InventoryUnavailable { .. })
	));
}

#[test]
fn an_undeclared_request_default_on_a_legacy_profile_is_reported() {
	let desired =
		parse("[radarr]\nmanaged_profiles = [\"Crisp UHD\"]\ndefault_profile = \"Crisp UHD\"");
	let live = |default: &str| LiveState {
		seerr: BTreeMap::from([(
			ArrKind::Radarr,
			fields(&[(keys::DEFAULT_PROFILE, text(default))]),
		)]),
		arrs: BTreeMap::from([(
			ArrKind::Radarr,
			ArrLive {
				settings: fields(&[(keys::RECYCLE_BIN, text("/srv/films/.trash"))]),
				profiles: Some(vec![profile("Crisp UHD", &[], &[])]),
				members: vec![Member {
					kind: MemberKind::Movie,
					id: 1,
					profile: "Crisp UHD".to_owned(),
				}],
				..ArrLive::default()
			},
		)]),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live("Archive UHD"));

	let finding = find(
		&report,
		&Subject::Seerr(ArrKind::Radarr),
		keys::DEFAULT_PROFILE,
	);
	assert_eq!(finding.cause, Cause::RequestDefaults);
	assert_eq!(
		finding.remedy,
		Remedy::Recommend(Write::Set {
			subject: Subject::Seerr(ArrKind::Radarr),
			key: keys::DEFAULT_PROFILE.to_owned(),
			value: text("Crisp UHD"),
		})
	);

	assert_eq!(evaluate(&desired, &live("Crisp UHD")).findings.len(), 0);
}

#[test]
fn target_follows_each_mode() {
	let always = Setting {
		rule: Rule::Equals(Value::Int(4)),
		enforce: Enforce::Always,
	};
	assert_eq!(target(&always, None), Ok(Some(Value::Int(4))));
	assert_eq!(target(&always, Some(&Value::Int(4))), Ok(None));
	assert_eq!(
		target(&always, Some(&Value::Int(9))),
		Ok(Some(Value::Int(4)))
	);
	assert_eq!(target(&always, Some(&text("4"))), Err(text("4")));

	let if_unset = Setting {
		rule: Rule::Equals(text("deu")),
		enforce: Enforce::IfUnset,
	};
	assert_eq!(target(&if_unset, None), Ok(Some(text("deu"))));
	assert_eq!(target(&if_unset, Some(&text(" "))), Ok(Some(text("deu"))));
	assert_eq!(target(&if_unset, Some(&text("spa"))), Ok(None));
	assert_eq!(target(&if_unset, Some(&Value::Int(1))), Ok(None));

	let contains = Setting {
		rule: Rule::Contains(names(&["b", "a"])),
		enforce: Enforce::Report,
	};
	assert_eq!(
		target(&contains, Some(&list(&["c", "b"]))),
		Ok(Some(list(&["c", "b", "a"])))
	);
	assert_eq!(target(&contains, Some(&list(&["a", "b", "c"]))), Ok(None));
	assert_eq!(
		target(&contains, Some(&list(&[]))),
		Ok(Some(list(&["a", "b"])))
	);
	assert_eq!(
		target(&contains, Some(&Value::Bool(true))),
		Err(Value::Bool(true))
	);
}
