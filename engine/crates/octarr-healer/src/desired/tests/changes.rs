//! Outside changes between two snapshots.

use super::*;

const SECRET: &str = "k3y-that-must-not-leak";

fn indexer_key(id: &str) -> ObjectKey {
	ObjectKey::new("prowlarr", ObjectKind::Indexer, id)
}

fn client_key() -> ObjectKey {
	ObjectKey::new("qbittorrent", ObjectKind::ClientPreferences, "preferences")
}

fn indexer(enabled: bool, priority: i64) -> Node {
	map(&[
		("name", node_text("Example Indexer")),
		("enable", Node::Bool(enabled)),
		("priority", Node::Int(priority)),
		(
			"fields",
			Node::List(vec![
				map(&[
					("name", node_text("baseUrl")),
					("value", node_text("https://indexer.example")),
				]),
				map(&[("name", node_text("apiKey")), ("value", node_text(SECRET))]),
			]),
		),
		("tags", Node::List(vec![Node::Int(1)])),
	])
}

fn preferences(limit: i64) -> Node {
	map(&[
		(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(limit)),
		(keys::DONT_COUNT_SLOW_TORRENTS, Node::Bool(false)),
		(keys::NETWORK_INTERFACE, node_text("tun0")),
		("web_ui_password", node_text(SECRET)),
	])
}

/// A snapshot at `revision` holding these objects in full, with every read complete.
fn snapshot(revision: Revision, objects: &[(ObjectKey, Node)]) -> Snapshot {
	let mut snapshot = Snapshot::new(revision);
	for kind in [
		ObjectKind::Indexer,
		ObjectKind::QualityProfile,
		ObjectKind::Tag,
		ObjectKind::ClientPreferences,
		ObjectKind::MediaManagement,
	] {
		for app in ["prowlarr", "sonarr", "qbittorrent"] {
			snapshot.record_read(app, kind, Completeness::Complete);
		}
	}
	for (key, object) in objects {
		snapshot.insert(key.clone(), object.clone());
	}
	snapshot
}

fn own(key: ObjectKey, revision: Revision, change: OwnChange) -> OwnWrite {
	OwnWrite {
		key,
		revision,
		outcome: WriteOutcome::Succeeded,
		change,
	}
}

fn set(path: &str, value: Node) -> OwnChange {
	OwnChange::Updated(vec![FieldWrite {
		path: path.to_owned(),
		op: FieldOp::Set(value),
	}])
}

fn with(mut object: Node, key: &str, value: Node) -> Node {
	if let Node::Map(fields) = &mut object {
		fields.insert(key.to_owned(), value);
	}
	object
}

fn without(mut object: Node, key: &str) -> Node {
	if let Node::Map(fields) = &mut object {
		fields.remove(key);
	}
	object
}

fn assert_no_secret(changes: &[OutsideChange]) {
	let shown = format!("{changes:?}");
	assert!(!shown.contains(SECRET), "a credential leaked: {shown}");
	for change in changes {
		assert!(!change.to_string().contains(SECRET));
	}
}

fn paths(change: &OutsideChange) -> Vec<&str> {
	change
		.fields
		.iter()
		.map(|field| field.path.as_str())
		.collect()
}

#[test]
fn snapshots_never_hold_a_credential() {
	let snapshot = snapshot(
		1,
		&[
			(indexer_key("1"), indexer(true, 25)),
			(client_key(), preferences(4)),
		],
	);

	assert_eq!(snapshot.len(), 2);
	assert!(!snapshot.is_empty());
	assert_eq!(snapshot.revision(), 1);
	assert!(!format!("{snapshot:?}").contains(SECRET));
	let Some(stored) = snapshot.get(&indexer_key("1")) else {
		panic!("the indexer is stored");
	};
	assert_eq!(stored.masked_paths(), ["fields[name=apiKey].value"]);
	assert_eq!(snapshot.iter().count(), 2);
	assert_eq!(
		Snapshot::new(0).completeness("prowlarr", ObjectKind::Indexer),
		Completeness::Incomplete
	);
}

#[test]
fn identical_snapshots_have_no_changes() {
	let before = snapshot(
		1,
		&[
			(indexer_key("1"), indexer(true, 25)),
			(client_key(), preferences(4)),
		],
	);
	let after = snapshot(
		2,
		&[
			(indexer_key("1"), indexer(true, 25)),
			(client_key(), preferences(4)),
		],
	);
	assert_eq!(compare(&before, &after, &[]).len(), 0);
	assert_eq!(compare(&Snapshot::new(1), &Snapshot::new(2), &[]).len(), 0);
}

#[test]
fn a_deleted_enabled_indexer_notifies_at_once_with_an_executable_offer() {
	let before = snapshot(
		1,
		&[
			(indexer_key("1"), indexer(true, 25)),
			(indexer_key("2"), indexer(false, 10)),
		],
	);
	let after = snapshot(2, &[]);

	let changes = compare(&before, &after, &[]);

	assert_no_secret(&changes);
	assert_eq!(changes.len(), 2);
	let enabled = &changes[0];
	assert_eq!(enabled.kind, ChangeKind::Deleted);
	assert!(enabled.urgent);
	assert_eq!(enabled.after, None);
	let Restore::Recreate { payload, reenter } = &enabled.restore else {
		panic!("a deleted indexer is offered back");
	};
	// The payload holds no mask: the masked key is left out, to be entered again
	assert_eq!(reenter, &["fields[name=apiKey].value"]);
	assert!(
		!payload.to_string().contains(crate::diagnose::REDACTED),
		"{payload}"
	);
	assert!(payload.to_string().contains("https://indexer.example"));
	assert!(payload.to_string().contains("\"apiKey\""));
	// What is shown is the masked object, kept apart from the payload
	assert!(
		enabled
			.before
			.as_ref()
			.is_some_and(|before| before.to_string().contains(crate::diagnose::REDACTED))
	);
	assert_eq!(enabled.to_string(), "prowlarr indexer 1 deleted");

	// A disabled indexer going away waits for the digest
	assert!(!changes[1].urgent);
	assert_eq!(Restore::CLASS, crate::diagnose::ActionClass::A3);
	assert_eq!(OutsideChange::CAUSE, crate::cause::Cause::OutsideChange);
}

#[test]
fn indexer_enablement_is_read_in_every_spelling() {
	for flag in [
		"enableRss",
		"enableAutomaticSearch",
		"enableInteractiveSearch",
		"enabled",
	] {
		let object = map(&[("name", node_text("Example")), (flag, Node::Bool(true))]);
		let before = snapshot(1, &[(indexer_key("5"), object.clone())]);
		let after = snapshot(2, &[]);
		let changes = compare(&before, &after, &[]);
		assert!(changes[0].urgent, "{flag}");

		// Switched off in place, it is just as urgent
		let off = with(object, flag, Node::Bool(false));
		let after = snapshot(2, &[(indexer_key("5"), off)]);
		let changes = compare(&before, &after, &[]);
		assert!(changes[0].urgent, "{flag}");
	}
}

#[test]
fn a_missing_object_from_an_incomplete_read_is_not_deleted() {
	let before = snapshot(1, &[(indexer_key("1"), indexer(true, 25))]);
	for read in [Completeness::Incomplete, Completeness::Failed] {
		let mut after = Snapshot::new(2);
		after.record_read("prowlarr", ObjectKind::Indexer, read);
		assert_eq!(compare(&before, &after, &[]).len(), 0, "{read:?}");
	}
	// Never recorded counts as incomplete
	assert_eq!(compare(&before, &Snapshot::new(2), &[]).len(), 0);

	// Nor is an object new just because the read before it was incomplete
	let mut partial = Snapshot::new(1);
	partial.record_read("prowlarr", ObjectKind::Indexer, Completeness::Failed);
	let after = snapshot(2, &[(indexer_key("1"), indexer(true, 25))]);
	assert_eq!(compare(&partial, &after, &[]).len(), 0);
}

#[test]
fn recreation_needs_a_whole_object_of_a_kind_that_can_be_created() {
	let mut before = snapshot(1, &[(client_key(), preferences(4))]);
	before.insert_partial(indexer_key("3"), indexer(true, 1));
	let media = ObjectKey::new("sonarr", ObjectKind::MediaManagement, "1");
	before.insert(media.clone(), map(&[("recycleBin", node_text("/srv/x"))]));
	let after = snapshot(2, &[]);

	let changes = compare(&before, &after, &[]);

	let restores: Vec<(&ObjectKey, &Restore)> = changes
		.iter()
		.map(|change| (&change.key, &change.restore))
		.collect();
	assert_eq!(
		restores,
		[
			(
				&indexer_key("3"),
				&Restore::Unavailable(Unavailable::PartialRead)
			),
			(&client_key(), &Restore::Unavailable(Unavailable::Singleton)),
			(&media, &Restore::Unavailable(Unavailable::Singleton)),
		]
	);

	// A singleton that appears is not offered for removal either
	let changes = compare(
		&snapshot(1, &[]),
		&snapshot(2, &[(client_key(), preferences(4))]),
		&[],
	);
	assert_eq!(
		changes[0].restore,
		Restore::Unavailable(Unavailable::Singleton)
	);
}

#[test]
fn an_added_object_is_offered_for_removal() {
	let tag = ObjectKey::new("sonarr", ObjectKind::Tag, "4");
	let after = snapshot(2, &[(tag.clone(), map(&[("label", node_text("manual"))]))]);

	let changes = compare(&snapshot(1, &[]), &after, &[]);

	assert_eq!(changes.len(), 1);
	assert_eq!(changes[0].key, tag);
	assert_eq!(changes[0].kind, ChangeKind::Added);
	assert_eq!(changes[0].restore, Restore::Remove);
	assert!(!changes[0].urgent);
}

#[test]
fn a_changed_limit_shows_before_and_after_and_offers_both_fixes() {
	let before = snapshot(1, &[(client_key(), preferences(4))]);
	let after = snapshot(2, &[(client_key(), preferences(6))]);

	let changes = compare(&before, &after, &[]);

	assert_no_secret(&changes);
	assert_eq!(changes.len(), 1);
	let change = &changes[0];
	assert_eq!(change.kind, ChangeKind::Modified);
	assert_eq!(
		change.fields,
		[FieldChange {
			path: keys::MAX_ACTIVE_DOWNLOADS.to_owned(),
			before: Some(Node::Int(4)),
			after: Some(Node::Int(6)),
		}]
	);
	assert_eq!(
		change.restore,
		Restore::Revert {
			fields: vec![(keys::MAX_ACTIVE_DOWNLOADS.to_owned(), Some(Node::Int(4)))],
			reenter: Vec::new(),
			credential_added: Vec::new(),
		}
	);
	assert_eq!(
		change.to_string(),
		"qbittorrent client preferences preferences modified; max_active_downloads: 4 → 6"
	);

	// The desired state enforces the limit, so drift correction puts it back on its own
	assert_eq!(change.enforced_fields(&full()).len(), 1);
	assert_eq!(change.enforced_fields(&DesiredState::default()).len(), 0);
}

#[test]
fn an_interface_binding_is_never_offered_back() {
	// Moved from the host interface to the tunnel: shown, never offered back
	let before = snapshot(
		1,
		&[(
			client_key(),
			with(preferences(4), keys::NETWORK_INTERFACE, node_text("eth0")),
		)],
	);
	let after = snapshot(2, &[(client_key(), preferences(4))]);
	let changes = compare(&before, &after, &[]);
	assert_eq!(paths(&changes[0]), [keys::NETWORK_INTERFACE]);
	assert_eq!(
		changes[0].restore,
		Restore::Unavailable(Unavailable::Withheld)
	);

	// The field went missing: still nothing offered for it, while the rest is
	let before = snapshot(
		1,
		&[(
			client_key(),
			with(
				preferences(4),
				"current_interface_address",
				node_text("192.0.2.7"),
			),
		)],
	);
	let after = snapshot(
		2,
		&[(
			client_key(),
			without(preferences(5), keys::NETWORK_INTERFACE),
		)],
	);
	let changes = compare(&before, &after, &[]);
	let Restore::Revert { fields, .. } = &changes[0].restore else {
		panic!("the limit is offered back: {:?}", changes[0].restore);
	};
	assert_eq!(
		fields,
		&[(keys::MAX_ACTIVE_DOWNLOADS.to_owned(), Some(Node::Int(4)))]
	);
	assert!(!format!("{:?}", changes[0].restore).contains("tun0"));
	assert!(!format!("{:?}", changes[0].restore).contains("192.0.2.7"));

	// A deleted object is recreated without its binding
	let key = ObjectKey::new("prowlarr", ObjectKind::Indexer, "8");
	let bound = with(indexer(true, 2), "bindInterface", node_text("eth0"));
	let changes = compare(&snapshot(1, &[(key, bound)]), &snapshot(2, &[]), &[]);
	let Restore::Recreate { payload, .. } = &changes[0].restore else {
		panic!("the indexer is offered back");
	};
	assert!(!payload.to_string().contains("eth0"), "{payload}");
}

#[test]
fn nested_changes_are_named_by_their_path() {
	let edited = with(
		with(
			indexer(true, 25),
			"fields",
			Node::List(vec![
				map(&[
					("name", node_text("apiKey")),
					("value", node_text("another-key")),
				]),
				map(&[
					("name", node_text("baseUrl")),
					("value", node_text("https://mirror.example")),
				]),
			]),
		),
		"tags",
		Node::List(vec![Node::Int(1), Node::Int(2)]),
	);
	let before = snapshot(1, &[(indexer_key("1"), indexer(true, 25))]);
	let after = snapshot(2, &[(indexer_key("1"), edited)]);

	let changes = compare(&before, &after, &[]);

	assert_no_secret(&changes);
	// A changed key is invisible behind its mask; the reordered list is matched by name
	assert_eq!(paths(&changes[0]), ["fields[name=baseUrl].value", "tags"]);
}

#[test]
fn revert_never_removes_or_blanks_a_credential() {
	let key = ObjectKey::new("sonarr", ObjectKind::MediaManagement, "1");
	let before = snapshot(
		1,
		&[(
			key.clone(),
			map(&[
				("password", node_text(SECRET)),
				("token", node_text("")),
				("recycleBin", node_text("")),
			]),
		)],
	);
	let after = snapshot(
		2,
		&[(
			key,
			map(&[
				("password", node_text("")),
				("token", node_text("fresh-token")),
				("apiKey", node_text("new-key")),
				("recycleBin", node_text("/r")),
			]),
		)],
	);

	let changes = compare(&before, &after, &[]);

	assert_no_secret(&changes);
	assert_eq!(
		changes[0].restore,
		Restore::Revert {
			fields: vec![("recycleBin".to_owned(), Some(node_text("")))],
			reenter: vec!["password".to_owned()],
			credential_added: vec!["apiKey".to_owned(), "token".to_owned()],
		}
	);
}

#[test]
fn octarrs_own_writes_are_not_outside_changes() {
	let before = snapshot(
		10,
		&[
			(client_key(), preferences(2)),
			(indexer_key("1"), indexer(true, 25)),
		],
	);
	let after = snapshot(
		20,
		&[
			(client_key(), preferences(4)),
			(indexer_key("2"), indexer(true, 5)),
		],
	);
	let ledger = [
		own(
			client_key(),
			12,
			set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
		),
		own(indexer_key("1"), 13, OwnChange::Deleted),
		own(indexer_key("2"), 14, OwnChange::Created),
	];

	assert_eq!(compare(&before, &after, &ledger).len(), 0);
	assert_eq!(compare(&before, &after, &[]).len(), 3);
}

#[test]
fn only_successful_writes_between_the_snapshots_count() {
	let before = snapshot(
		10,
		&[
			(client_key(), preferences(2)),
			(indexer_key("1"), indexer(true, 25)),
		],
	);
	let after = snapshot(20, &[(client_key(), preferences(4))]);
	let ledgers = [
		// Before the earlier snapshot: a stale delete
		[
			own(
				client_key(),
				12,
				set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
			),
			own(indexer_key("1"), 9, OwnChange::Deleted),
		],
		// After the later snapshot
		[
			own(
				client_key(),
				12,
				set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
			),
			own(indexer_key("1"), 21, OwnChange::Deleted),
		],
		// Failed
		[
			own(
				client_key(),
				12,
				set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
			),
			OwnWrite {
				outcome: WriteOutcome::Failed,
				..own(indexer_key("1"), 15, OwnChange::Deleted)
			},
		],
	];
	for ledger in ledgers {
		let changes = compare(&before, &after, &ledger);
		assert_eq!(changes.len(), 1, "{ledger:?}");
		assert_eq!(changes[0].kind, ChangeKind::Deleted);
	}

	// A delete followed by a re-creation leaves the later deletion unattributed
	let ledger = [
		own(
			client_key(),
			12,
			set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
		),
		own(indexer_key("1"), 13, OwnChange::Deleted),
		own(indexer_key("1"), 14, OwnChange::Created),
	];
	assert_eq!(compare(&before, &after, &ledger).len(), 1);
}

#[test]
fn an_older_write_never_accounts_for_a_later_manual_revert() {
	let before = snapshot(10, &[(client_key(), preferences(2))]);
	let after = snapshot(20, &[(client_key(), preferences(4))]);
	// octarr set 4, then 6; someone put 4 back by hand
	let ledger = [
		own(
			client_key(),
			12,
			set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
		),
		own(
			client_key(),
			15,
			set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(6)),
		),
	];

	let changes = compare(&before, &after, &ledger);

	assert_eq!(changes.len(), 1);
	assert_eq!(changes[0].fields[0].after, Some(Node::Int(4)));
}

#[test]
fn an_unattributed_change_still_alerts_beside_an_own_write() {
	let before = snapshot(1, &[(client_key(), preferences(2))]);
	let after = snapshot(
		3,
		&[(
			client_key(),
			with(
				preferences(4),
				keys::DONT_COUNT_SLOW_TORRENTS,
				Node::Bool(true),
			),
		)],
	);
	let ledger = [own(
		client_key(),
		2,
		set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
	)];

	let changes = compare(&before, &after, &ledger);

	assert_eq!(changes.len(), 1);
	assert_eq!(paths(&changes[0]), [keys::DONT_COUNT_SLOW_TORRENTS]);
}

#[test]
fn a_value_changed_again_after_octarrs_write_alerts() {
	let before = snapshot(1, &[(client_key(), preferences(2))]);
	let after = snapshot(3, &[(client_key(), preferences(5))]);
	let ledger = [own(
		client_key(),
		2,
		set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
	)];

	let changes = compare(&before, &after, &ledger);

	assert_eq!(changes.len(), 1);
	assert_eq!(changes[0].fields[0].after, Some(Node::Int(5)));
}

#[test]
fn appended_entries_are_attributed_and_other_list_edits_are_not() {
	let names =
		|entries: &[&str]| Node::List(entries.iter().map(|entry| node_text(entry)).collect());
	let object = |entries: &[&str]| with(preferences(4), keys::EXCLUDED_FILE_NAMES, names(entries));
	let before = snapshot(1, &[(client_key(), object(&["*.iso"]))]);
	let append = |revision| {
		own(
			client_key(),
			revision,
			OwnChange::Updated(vec![FieldWrite {
				path: keys::EXCLUDED_FILE_NAMES.to_owned(),
				op: FieldOp::Append(vec![node_text("*.bat"), node_text("*.cmd")]),
			}]),
		)
	};

	// Exactly what octarr appended
	let after = snapshot(3, &[(client_key(), object(&["*.iso", "*.bat", "*.cmd"]))]);
	assert_eq!(compare(&before, &after, &[append(2)]).len(), 0);

	// Someone added an entry of their own at the same time
	let after = snapshot(
		3,
		&[(client_key(), object(&["*.iso", "*.bat", "*.cmd", "*.jar"]))],
	);
	assert_eq!(compare(&before, &after, &[append(2)]).len(), 1);

	// Someone removed an entry at the same time
	let after = snapshot(3, &[(client_key(), object(&["*.bat", "*.cmd"]))]);
	assert_eq!(compare(&before, &after, &[append(2)]).len(), 1);

	// Entries of a keyed list, one by one
	let tag = |id: i64, label: &str| map(&[("id", Node::Int(id)), ("label", node_text(label))]);
	let key = ObjectKey::new("sonarr", ObjectKind::ReleaseProfile, "1");
	let before = snapshot(
		1,
		&[(key.clone(), map(&[("tags", Node::List(vec![tag(1, "a")]))]))],
	);
	let after = snapshot(
		3,
		&[(
			key.clone(),
			map(&[(
				"tags",
				Node::List(vec![tag(1, "a"), tag(2, "b"), tag(3, "c")]),
			)]),
		)],
	);
	let ledger = [own(
		key,
		2,
		OwnChange::Updated(vec![FieldWrite {
			path: "tags".to_owned(),
			op: FieldOp::Append(vec![tag(2, "b")]),
		}]),
	)];
	let changes = compare(&before, &after, &ledger);
	assert_eq!(paths(&changes[0]), ["tags[id=3]"]);
}

#[test]
fn a_mask_matching_a_mask_is_not_attribution() {
	let before = snapshot(
		1,
		&[(
			client_key(),
			with(preferences(4), "web_ui_password", node_text("")),
		)],
	);
	let after = snapshot(3, &[(client_key(), preferences(4))]);
	let ledger = [own(
		client_key(),
		2,
		set("web_ui_password", node_text(SECRET)),
	)];

	let changes = compare(&before, &after, &ledger);

	assert_no_secret(&changes);
	assert_eq!(changes.len(), 1);
	assert_eq!(paths(&changes[0]), ["web_ui_password"]);

	// The same for the value of a name and value pair
	let key = ObjectKey::new("sonarr", ObjectKind::Indexer, "3");
	let before = snapshot(1, &[(key.clone(), map(&[("name", node_text("apiKey"))]))]);
	let after = snapshot(
		3,
		&[(
			key.clone(),
			map(&[("name", node_text("apiKey")), ("value", node_text(SECRET))]),
		)],
	);
	let ledger = [own(key, 2, set("value", node_text(SECRET)))];
	assert_eq!(compare(&before, &after, &ledger).len(), 1);
}

#[test]
fn an_interface_binding_inside_a_composite_value_is_never_offered_back() {
	// A parent map that held a binding was removed: putting it back would bind the host
	let connection = |interface: &str| {
		map(&[
			(keys::NETWORK_INTERFACE, node_text(interface)),
			("port", Node::Int(6881)),
		])
	};
	let before = snapshot(
		1,
		&[(
			client_key(),
			with(preferences(4), "connection", connection("eth0")),
		)],
	);
	let after = snapshot(2, &[(client_key(), preferences(5))]);
	let changes = compare(&before, &after, &[]);
	assert_eq!(
		paths(&changes[0]),
		["connection", keys::MAX_ACTIVE_DOWNLOADS]
	);
	let Restore::Revert { fields, .. } = &changes[0].restore else {
		panic!("the limit is offered back: {:?}", changes[0].restore);
	};
	assert_eq!(
		fields,
		&[(keys::MAX_ACTIVE_DOWNLOADS.to_owned(), Some(Node::Int(4)))]
	);
	assert!(!format!("{:?}", changes[0].restore).contains("eth0"));

	// The same when only the parent changed and nothing else did
	let before = snapshot(
		1,
		&[(
			client_key(),
			with(preferences(4), "connection", connection("eth0")),
		)],
	);
	let after = snapshot(2, &[(client_key(), preferences(4))]);
	assert_eq!(
		compare(&before, &after, &[])[0].restore,
		Restore::Unavailable(Unavailable::Withheld)
	);

	// A name and value pair that binds an interface, removed from a keyed list
	let pair =
		|name: &str, value: &str| map(&[("name", node_text(name)), ("value", node_text(value))]);
	let key = ObjectKey::new("prowlarr", ObjectKind::Indexer, "4");
	let object = |fields: Vec<Node>| map(&[("fields", Node::List(fields))]);
	let before = snapshot(
		1,
		&[(
			key.clone(),
			object(vec![
				pair("baseUrl", "https://a.example"),
				pair("bindAddress", "eth0"),
			]),
		)],
	);
	let after = snapshot(
		2,
		&[(
			key.clone(),
			object(vec![pair("baseUrl", "https://a.example")]),
		)],
	);
	let changes = compare(&before, &after, &[]);
	assert_eq!(paths(&changes[0]), ["fields[name=bindAddress]"]);
	assert_eq!(
		changes[0].restore,
		Restore::Unavailable(Unavailable::Withheld)
	);

	// And from a list that is not keyed, so it changes as a whole
	let before = snapshot(
		1,
		&[(
			key.clone(),
			map(&[(
				"fields",
				Node::List(vec![node_text("x"), pair("bindAddress", "eth0")]),
			)]),
		)],
	);
	let after = snapshot(2, &[(key.clone(), map(&[("fields", Node::List(vec![]))]))]);
	let changes = compare(&before, &after, &[]);
	assert_eq!(
		changes[0].restore,
		Restore::Unavailable(Unavailable::Withheld)
	);
}

#[test]
fn a_recreated_object_carries_no_binding_held_as_a_pair() {
	let pair =
		|name: &str, value: &str| map(&[("name", node_text(name)), ("value", node_text(value))]);
	let key = ObjectKey::new("prowlarr", ObjectKind::Indexer, "4");
	let bound = map(&[
		("name", node_text("Example Indexer")),
		(
			"settings",
			map(&[(
				"fields",
				Node::List(vec![
					pair("baseUrl", "https://a.example"),
					pair("current_network_interface", "eth0"),
				]),
			)]),
		),
	]);
	let changes = compare(&snapshot(1, &[(key, bound)]), &snapshot(2, &[]), &[]);
	let Restore::Recreate { payload, .. } = &changes[0].restore else {
		panic!("the indexer is offered back");
	};
	let shown = payload.to_string();
	assert!(
		!shown.contains("eth0") && !shown.contains("interface"),
		"{shown}"
	);
	assert!(shown.contains("https://a.example"), "{shown}");
}

#[test]
fn a_field_a_partial_read_left_out_is_unknown_and_never_written() {
	let complete = with(preferences(4), "web_ui_password", node_text(""));
	let mut after = snapshot(2, &[]);
	after.insert_partial(client_key(), without(preferences(5), "web_ui_password"));

	let changes = compare(
		&snapshot(1, &[(client_key(), complete.clone())]),
		&after,
		&[],
	);

	// The limit is known to have changed; the password is not known at all
	assert_eq!(paths(&changes[0]), [keys::MAX_ACTIVE_DOWNLOADS]);
	let Restore::Revert { fields, .. } = &changes[0].restore else {
		panic!("the limit is offered back: {:?}", changes[0].restore);
	};
	assert_eq!(
		fields,
		&[(keys::MAX_ACTIVE_DOWNLOADS.to_owned(), Some(Node::Int(4)))]
	);

	// Nor does a field the earlier partial read left out read as added
	let mut before = snapshot(1, &[]);
	before.insert_partial(client_key(), without(preferences(4), "web_ui_password"));
	let after = snapshot(2, &[(client_key(), complete)]);
	assert_eq!(compare(&before, &after, &[]).len(), 0);
}

#[test]
fn writes_at_the_earlier_snapshot_are_already_in_it() {
	let before = snapshot(10, &[(indexer_key("1"), indexer(true, 25))]);
	let after = snapshot(20, &[]);

	// A delete recorded at the earlier snapshot's revision is stale
	let stale = [own(indexer_key("1"), 10, OwnChange::Deleted)];
	let changes = compare(&before, &after, &stale);
	assert_eq!(changes.len(), 1);
	assert_eq!(changes[0].kind, ChangeKind::Deleted);

	// One at the later snapshot's revision is in the window
	let current = [own(indexer_key("1"), 20, OwnChange::Deleted)];
	assert_eq!(compare(&before, &after, &current).len(), 0);

	// The same bounds hold for a field write
	let before = snapshot(10, &[(client_key(), preferences(2))]);
	let after = snapshot(20, &[(client_key(), preferences(4))]);
	let write = |revision| {
		[own(
			client_key(),
			revision,
			set(keys::MAX_ACTIVE_DOWNLOADS, Node::Int(4)),
		)]
	};
	assert_eq!(compare(&before, &after, &write(10)).len(), 1);
	assert_eq!(compare(&before, &after, &write(20)).len(), 0);
}

#[test]
fn successive_appends_to_one_list_are_attributed_together() {
	let names =
		|entries: &[&str]| Node::List(entries.iter().map(|entry| node_text(entry)).collect());
	let object = |entries: &[&str]| with(preferences(4), keys::EXCLUDED_FILE_NAMES, names(entries));
	let write = |revision, op| {
		own(
			client_key(),
			revision,
			OwnChange::Updated(vec![FieldWrite {
				path: keys::EXCLUDED_FILE_NAMES.to_owned(),
				op,
			}]),
		)
	};
	let append = |revision, entry: &str| write(revision, FieldOp::Append(vec![node_text(entry)]));
	let before = snapshot(1, &[(client_key(), object(&["*.iso"]))]);
	let after = snapshot(9, &[(client_key(), object(&["*.iso", "*.bat", "*.cmd"]))]);

	// A, then B: both are octarr's
	let ledger = [append(2, "*.bat"), append(3, "*.cmd")];
	assert_eq!(compare(&before, &after, &ledger).len(), 0);

	// A set of the list, then an append: the list holds both
	let ledger = [
		write(2, FieldOp::Set(names(&["*.iso", "*.bat"]))),
		append(3, "*.cmd"),
	];
	assert_eq!(compare(&before, &after, &ledger).len(), 0);

	// An append before a later set no longer counts: the set replaced the list
	let ledger = [
		append(2, "*.cmd"),
		write(3, FieldOp::Set(names(&["*.iso", "*.bat"]))),
	];
	assert_eq!(compare(&before, &after, &ledger).len(), 1);

	// An append before the object was created again no longer counts either
	let ledger = [
		append(2, "*.bat"),
		own(client_key(), 3, OwnChange::Created),
		append(4, "*.cmd"),
	];
	assert_eq!(compare(&before, &after, &ledger).len(), 1);
}

#[test]
fn a_binding_pair_held_under_a_map_key_is_never_recreated() {
	let key = ObjectKey::new("prowlarr", ObjectKind::Indexer, "6");
	let bound = map(&[
		("name", node_text("Example Indexer")),
		(
			"binding",
			map(&[
				("name", node_text("bindAddress")),
				("value", node_text("eth0")),
			]),
		),
		("priority", Node::Int(3)),
	]);

	let changes = compare(&snapshot(1, &[(key, bound)]), &snapshot(2, &[]), &[]);

	let Restore::Recreate { payload, .. } = &changes[0].restore else {
		panic!("the indexer is offered back: {:?}", changes[0].restore);
	};
	let shown = payload.to_string();
	assert!(
		!shown.contains("eth0") && !shown.contains("binding"),
		"{shown}"
	);
	assert!(shown.contains("priority"), "{shown}");
}

#[test]
fn a_positional_leaf_inside_a_binding_pair_is_never_reverted() {
	// Pairs labelled by `key` are not matched by name, so they are compared by position
	let pair =
		|key: &str, value: &str| map(&[("key", node_text(key)), ("value", node_text(value))]);
	let object = |interface: &str, port: &str| {
		map(&[(
			"fields",
			Node::List(vec![pair("bindAddress", interface), pair("port", port)]),
		)])
	};
	let key = ObjectKey::new("prowlarr", ObjectKind::Indexer, "7");
	let before = snapshot(1, &[(key.clone(), object("eth0", "1"))]);
	let after = snapshot(2, &[(key.clone(), object("tun0", "2"))]);

	let changes = compare(&before, &after, &[]);

	assert_eq!(paths(&changes[0]), ["fields[0].value", "fields[1].value"]);
	let Restore::Revert { fields, .. } = &changes[0].restore else {
		panic!("the port is offered back: {:?}", changes[0].restore);
	};
	assert_eq!(
		fields,
		&[("fields[1].value".to_owned(), Some(node_text("1")))]
	);
	assert!(!format!("{:?}", changes[0].restore).contains("eth0"));

	// Only the binding changed: nothing is offered
	let after = snapshot(2, &[(key, object("tun0", "1"))]);
	assert_eq!(
		compare(&before, &after, &[])[0].restore,
		Restore::Unavailable(Unavailable::Withheld)
	);
}

#[test]
fn a_list_a_partial_read_may_have_cut_short_is_not_compared_whole() {
	let account = |user: &str, password: Option<&str>| {
		let mut fields = vec![("user", node_text(user))];
		if let Some(password) = password {
			fields.push(("password", node_text(password)));
		}
		map(&fields)
	};
	let complete = with(
		preferences(4),
		"accounts",
		Node::List(vec![account("a", Some("")), account("b", None)]),
	);
	let mut after = snapshot(2, &[]);
	after.insert_partial(
		client_key(),
		with(
			preferences(5),
			"accounts",
			Node::List(vec![account("b", None)]),
		),
	);

	let changes = compare(&snapshot(1, &[(client_key(), complete)]), &after, &[]);

	assert_eq!(paths(&changes[0]), [keys::MAX_ACTIVE_DOWNLOADS]);
	let Restore::Revert { fields, .. } = &changes[0].restore else {
		panic!("the limit is offered back: {:?}", changes[0].restore);
	};
	assert_eq!(
		fields,
		&[(keys::MAX_ACTIVE_DOWNLOADS.to_owned(), Some(Node::Int(4)))]
	);
}

#[test]
fn a_write_inside_a_list_ends_what_an_older_append_accounts_for() {
	let names =
		|entries: &[&str]| Node::List(entries.iter().map(|entry| node_text(entry)).collect());
	let object = |entries: &[&str]| with(preferences(4), keys::EXCLUDED_FILE_NAMES, names(entries));
	let write = |revision, path: String, op| {
		own(
			client_key(),
			revision,
			OwnChange::Updated(vec![FieldWrite { path, op }]),
		)
	};
	let before = snapshot(1, &[(client_key(), object(&["*.iso"]))]);
	// Appended A, set that slot to B, then someone put A back
	let after = snapshot(9, &[(client_key(), object(&["*.iso", "*.bat"]))]);
	let ledger = [
		write(
			2,
			keys::EXCLUDED_FILE_NAMES.to_owned(),
			FieldOp::Append(vec![node_text("*.bat")]),
		),
		write(
			3,
			format!("{}[1]", keys::EXCLUDED_FILE_NAMES),
			FieldOp::Set(node_text("*.cmd")),
		),
	];

	let changes = compare(&before, &after, &ledger);

	assert_eq!(changes.len(), 1);
	assert_eq!(paths(&changes[0]), [keys::EXCLUDED_FILE_NAMES]);

	// Without the write inside it, the append still accounts for the list
	assert_eq!(compare(&before, &after, &ledger[..1]).len(), 0);
}

#[test]
fn a_binding_is_withheld_whatever_punctuation_its_keys_hold() {
	// Keys with dots and brackets in them would mislead a reading of the shown path
	let pair =
		|name: &str, value: &str| map(&[("key", node_text(name)), ("value", node_text(value))]);
	let object = |interface: &str| {
		map(&[(
			"conn.v2",
			map(&[(
				"fields[0]",
				Node::List(vec![pair("bindAddress", interface), pair("port", "1")]),
			)]),
		)])
	};
	let key = ObjectKey::new("prowlarr", ObjectKind::Indexer, "9");
	let before = snapshot(1, &[(key.clone(), object("eth0"))]);
	let after = snapshot(2, &[(key, object("tun0"))]);

	let changes = compare(&before, &after, &[]);

	assert_eq!(paths(&changes[0]), ["conn.v2.fields[0][0].value"]);
	assert_eq!(
		changes[0].restore,
		Restore::Unavailable(Unavailable::Withheld)
	);
}

#[test]
fn a_replaced_value_holding_a_list_at_any_depth_is_not_compared_on_a_partial_read() {
	let outer = map(&[("list", Node::List(vec![node_text("a")]))]);
	let complete = with(preferences(4), "outer", outer);
	let mut after = snapshot(2, &[]);
	after.insert_partial(client_key(), with(preferences(5), "outer", Node::Null));

	let changes = compare(
		&snapshot(1, &[(client_key(), complete.clone())]),
		&after,
		&[],
	);

	assert_eq!(paths(&changes[0]), [keys::MAX_ACTIVE_DOWNLOADS]);
	let Restore::Revert { fields, .. } = &changes[0].restore else {
		panic!("the limit is offered back: {:?}", changes[0].restore);
	};
	assert_eq!(
		fields,
		&[(keys::MAX_ACTIVE_DOWNLOADS.to_owned(), Some(Node::Int(4)))]
	);

	// Read in full, the same change is shown and offered back
	let after = snapshot(
		2,
		&[(client_key(), with(preferences(5), "outer", Node::Null))],
	);
	let changes = compare(&snapshot(1, &[(client_key(), complete)]), &after, &[]);
	assert_eq!(paths(&changes[0]), [keys::MAX_ACTIVE_DOWNLOADS, "outer"]);
}

#[test]
fn a_later_write_inside_the_list_ends_what_an_append_accounts_for_by_entry() {
	let entry =
		|name: &str, value: &str| map(&[("name", node_text(name)), ("value", node_text(value))]);
	let key = ObjectKey::new("sonarr", ObjectKind::Indexer, "5");
	let object = |fields: Vec<Node>| map(&[("fields", Node::List(fields))]);
	let before = snapshot(1, &[(key.clone(), object(vec![entry("a", "1")]))]);
	// octarr appended b, then wrote its slot by position; someone put b back as appended
	let after = snapshot(
		9,
		&[(key.clone(), object(vec![entry("a", "1"), entry("b", "2")]))],
	);
	let append = own(
		key.clone(),
		2,
		OwnChange::Updated(vec![FieldWrite {
			path: "fields".to_owned(),
			op: FieldOp::Append(vec![entry("b", "2")]),
		}]),
	);
	let slot = own(key, 3, set("fields[1].value", node_text("3")));

	let changes = compare(&before, &after, &[append.clone(), slot]);

	assert_eq!(changes.len(), 1);
	assert_eq!(paths(&changes[0]), ["fields[name=b]"]);

	// The append alone still accounts for the entry
	assert_eq!(compare(&before, &after, &[append]).len(), 0);
}

#[test]
fn a_child_set_after_a_parent_set_leaves_the_parent_set_accounting_for_its_fields() {
	let key = ObjectKey::new("sonarr", ObjectKind::MediaManagement, "settings");
	let object =
		|a: i64, b: i64| map(&[("settings", map(&[("a", Node::Int(a)), ("b", Node::Int(b))]))]);
	let before = snapshot(1, &[(key.clone(), object(1, 1))]);
	let after = snapshot(9, &[(key.clone(), object(2, 2))]);
	let ledger = [
		own(
			key.clone(),
			2,
			set("settings", map(&[("a", Node::Int(2)), ("b", Node::Int(2))])),
		),
		own(key, 3, set("settings.b", Node::Int(2))),
	];

	assert_eq!(compare(&before, &after, &ledger).len(), 0);
}
