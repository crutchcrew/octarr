//! Properties of the whole module over generated documents, live states and objects.

use std::fmt::Write as _;

use proptest::collection::{btree_map, vec};
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;

use super::*;

/// Interface names worth trying: the tunnel, near misses and host interfaces.
const INTERFACES: &[&str] = &[
	"tun0", "tun1", "wg0", "wg15", "eth0", "ens18", "lo", "", " ", "tun", "wg", "tun*", "*",
	"tun01", "TUN0", "tun0 ", "br0", "docker0", "wlan0", "any",
];

/// Credentials planted in generated objects; none may survive masking.
const SECRETS: &[&str] = &["planted-a1b2c3d4", "PLANTED-zz99", "planted/with/slashes"];

fn interface_name() -> impl Strategy<Value = String> {
	prop_oneof![
		select(INTERFACES).prop_map(str::to_owned),
		"[a-z]{0,4}[0-9]{0,3}",
		any::<String>(),
	]
}

fn client_document() -> impl Strategy<Value = String> {
	(
		interface_name(),
		any::<bool>(),
		option::of(1_i64..100),
		vec("[a-z*.]{1,6}", 0..4),
	)
		.prop_map(|(interface, enforce, limit, patterns)| {
			let mut document = format!(
				"[qbittorrent.preferences]\ncurrent_network_interface = {{ want = {}, enforce = {enforce} }}\n",
				toml_string(&interface)
			);
			// Writing to a string does not fail
			if let Some(limit) = limit {
				let _ = writeln!(
					document,
					"max_active_downloads = {{ want = {limit}, enforce = true }}"
				);
			}
			if !patterns.is_empty() {
				let entries: Vec<String> =
					patterns.iter().map(|entry| toml_string(entry)).collect();
				let _ = writeln!(
					document,
					"excluded_file_names = {{ want_contains = [{}], enforce = true }}",
					entries.join(", ")
				);
			}
			document
		})
}

/// A TOML basic string holding `text` exactly.
fn toml_string(text: &str) -> String {
	let mut out = String::from("\"");
	for character in text.chars() {
		match character {
			'"' => out.push_str("\\\""),
			'\\' => out.push_str("\\\\"),
			character if character.is_control() => {
				let _ = write!(out, "\\u{:04X}", u32::from(character) & 0xFFFF);
			}
			character => out.push(character),
		}
	}
	out.push('"');
	out
}

fn value() -> impl Strategy<Value = Value> {
	prop_oneof![
		any::<bool>().prop_map(Value::Bool),
		any::<i64>().prop_map(Value::Int),
		"[a-z]{0,3}".prop_map(Value::Text),
		vec("[a-z.*]{0,3}", 0..4).prop_map(Value::List),
	]
}

fn live_client() -> impl Strategy<Value = ClientLive> {
	(
		option::of(interface_name()),
		btree_map(
			select(
				&[
					keys::NETWORK_INTERFACE,
					keys::MAX_ACTIVE_DOWNLOADS,
					keys::DONT_COUNT_SLOW_TORRENTS,
					keys::EXCLUDED_FILE_NAMES,
				][..],
			)
			.prop_map(str::to_owned),
			value(),
			0..4,
		),
	)
		.prop_map(|(interface, settings)| ClientLive {
			interface,
			settings,
		})
}

fn tree(depth: u32) -> BoxedStrategy<Node> {
	let leaf = prop_oneof![
		Just(Node::Null),
		any::<bool>().prop_map(Node::Bool),
		any::<i64>().prop_map(Node::Int),
		"[a-z ]{0,8}".prop_map(Node::Text),
	];
	if depth == 0 {
		return leaf.boxed();
	}
	let key = prop_oneof![
		select(&["name", "enable", "priority", "baseUrl", "tags", "label"][..])
			.prop_map(str::to_owned),
		select(
			&[
				"apiKey",
				"PASSWORD",
				"x-api-key",
				"passkey",
				"Cookie",
				"auth_token"
			][..]
		)
		.prop_map(str::to_owned),
	];
	let secret = select(SECRETS).prop_flat_map(|secret| {
		prop_oneof![
			Just(Node::Text(secret.to_owned())),
			Just(Node::Text(format!("https://user:{secret}@host.example/x"))),
			Just(Node::Text(format!(
				"https://host.example/rss?passkey={secret}"
			))),
			Just(Node::Text(format!(
				"https://host.example/rss?%61pikey={secret}"
			))),
			Just(Node::Text(format!("Bearer {secret}"))),
			Just(Node::Text(format!(r#"{{"passkey":"{secret}","n":1}}"#))),
			Just(Node::Text(format!(
				"Authorization: Basic {secret}\r\n {secret}"
			))),
		]
	});
	let pair = (
		select(&["apiKey", "webhookUrl", "headers", "password"][..]),
		select(SECRETS),
	)
		.prop_map(|(name, secret)| {
			let value = if name == "webhookUrl" {
				format!("https://chat.example/hooks/{secret}")
			} else {
				secret.to_owned()
			};
			map(&[("name", node_text(name)), ("value", node_text(&value))])
		});
	prop_oneof![
		leaf,
		vec(tree(depth - 1), 0..3).prop_map(Node::List),
		btree_map(key.clone(), tree(depth - 1), 0..4).prop_map(Node::Map),
		(key, secret).prop_map(|(key, value)| {
			// A secret value under a credential key, or embedded where its text gives it away
			let key = if key.starts_with(char::is_uppercase) || key.contains('-') {
				key
			} else {
				format!("{key}Token")
			};
			Node::Map(BTreeMap::from([(key, value)]))
		}),
		pair,
	]
	.boxed()
}

/// A snapshot at `revision` holding these objects in full, with every read complete.
fn snapshot(revision: Revision, objects: Vec<(ObjectKey, Node)>) -> Snapshot {
	let mut snapshot = Snapshot::new(revision);
	for (key, object) in objects {
		snapshot.record_read(key.app.clone(), key.kind, Completeness::Complete);
		snapshot.insert(key, object);
	}
	snapshot
}

proptest! {
	#![proptest_config(ProptestConfig::with_cases(256))]

	#[test]
	fn only_tun0_is_ever_a_vpn_interface(name in interface_name()) {
		prop_assert_eq!(VpnInterface::new(&name).is_ok(), name == "tun0");
		if let Ok(interface) = VpnInterface::new(&name) {
			prop_assert_eq!(interface.as_str(), "tun0");
		}
	}

	#[test]
	fn no_plan_binds_anything_but_tun0(document in client_document(), live in live_client()) {
		let parsed = DesiredState::parse(&document);
		let Ok(desired) = parsed else {
			return Ok(());
		};
		if let Some(rule) = desired.client.as_ref().and_then(ClientPolicy::interface) {
			prop_assert_eq!(rule.want.as_str(), "tun0");
		}

		let report = evaluate(
			&desired,
			&LiveState { client: Some(live.clone()), ..LiveState::default() },
		);

		for write in report.writes() {
			match write {
				Write::BindInterface(interface) => prop_assert_eq!(interface.as_str(), "tun0"),
				Write::Set { key, .. } => prop_assert!(!keys::is_interface_key(key)),
				other => prop_assert!(false, "a client plan holds {:?}", other),
			}
		}
		for finding in &report.findings {
			if finding.key == keys::NETWORK_INTERFACE {
				prop_assert_eq!(finding.after.clone(), Some(Value::Text("tun0".to_owned())));
			}
		}

		// A client already on the tunnel is never told to move
		if desired.client.as_ref().and_then(ClientPolicy::interface).is_some() {
			let bound = ClientLive { interface: Some("tun0".to_owned()), ..live };
			let report =
				evaluate(&desired, &LiveState { client: Some(bound), ..LiveState::default() });
			prop_assert!(report.writes().all(|write| !matches!(write, Write::BindInterface(_))));
		}
	}

	#[test]
	fn no_restore_offer_carries_an_interface_binding(
		old in interface_name(),
		new in option::of(interface_name()),
		old_limit in 1_i64..50,
		new_limit in 1_i64..50,
	) {
		let key = ObjectKey::new("qbittorrent", ObjectKind::ClientPreferences, "preferences");
		let object = |interface: Option<String>, limit: i64| {
			let mut fields = BTreeMap::from([
				(keys::MAX_ACTIVE_DOWNLOADS.to_owned(), Node::Int(limit)),
			]);
			if let Some(interface) = interface {
				fields.insert(keys::NETWORK_INTERFACE.to_owned(), Node::Text(interface));
			}
			Node::Map(fields)
		};
		let before = snapshot(1, vec![(key.clone(), object(Some(old), old_limit))]);
		let after = snapshot(2, vec![(key, object(new, new_limit))]);

		for change in compare(&before, &after, &[]) {
			match &change.restore {
				Restore::Revert { fields, reenter, credential_added } => {
					prop_assert!(fields.iter().all(|(path, _)| !keys::is_interface_key(path)));
					prop_assert!(reenter.iter().chain(credential_added).all(|path| !keys::is_interface_key(path)));
				}
				Restore::Unavailable(_) => {}
				other => prop_assert!(false, "a settings object was offered {:?}", other),
			}
		}
	}

	#[test]
	fn the_hash_ignores_set_order(mut patterns in vec("[a-z*.]{1,6}", 1..6), seed in any::<u64>()) {
		let document = |patterns: &[String]| {
			let entries: Vec<String> = patterns.iter().map(|entry| toml_string(entry)).collect();
			format!(
				"[qbittorrent.preferences]\nexcluded_file_names = {{ want_contains = [{}], enforce = true }}",
				entries.join(", ")
			)
		};
		let first = DesiredState::parse(&document(&patterns)).map(|state| state.hash());
		let rotate = usize::try_from(seed % patterns.len() as u64).unwrap_or_default();
		patterns.rotate_left(rotate);
		let duplicate = patterns[0].clone();
		patterns.push(duplicate);
		let second = DesiredState::parse(&document(&patterns)).map(|state| state.hash());
		prop_assert_eq!(first, second);
	}

	#[test]
	fn the_hash_separates_different_limits(left in 1_i64..10_000, right in 1_i64..10_000) {
		let hash = |limit: i64| {
			DesiredState::parse(&format!(
				"qbittorrent.preferences.max_active_downloads = {{ want = {limit}, enforce = true }}"
			))
			.map(|state| state.hash())
		};
		prop_assert_eq!(hash(left) == hash(right), left == right);
	}

	#[test]
	fn want_contains_only_ever_adds(
		wanted in vec("[a-d]", 1..4),
		have in option::of(vec("[a-f]", 0..6)),
	) {
		let setting = Setting {
			rule: Rule::Contains(wanted.iter().cloned().collect()),
			enforce: Enforce::Always,
		};
		let live = have.clone().map(Value::List);

		let outcome = target(&setting, live.as_ref());

		let Ok(outcome) = outcome else {
			prop_assert!(false, "a list is never an unexpected shape");
			return Ok(());
		};
		let have = have.unwrap_or_default();
		match outcome {
			None => prop_assert!(wanted.iter().all(|entry| have.contains(entry))),
			Some(Value::List(after)) => {
				// What the app had stays, in order, at the front
				prop_assert_eq!(&after[..have.len()], &have[..]);
				prop_assert!(wanted.iter().all(|entry| after.contains(entry)));
				// Nothing that was neither there nor wanted appears
				prop_assert!(after.iter().all(|entry| have.contains(entry) || wanted.contains(entry)));
			}
			Some(other) => prop_assert!(false, "a list rule gave {:?}", other),
		}
	}

	#[test]
	fn if_unset_never_overwrites_a_choice(want in value(), have in value()) {
		let setting = Setting { rule: Rule::Equals(want), enforce: Enforce::IfUnset };
		let outcome = target(&setting, Some(&have));
		if have.is_unset() {
			prop_assert!(outcome.is_ok());
		} else {
			prop_assert_eq!(outcome, Ok(None));
		}
	}

	#[test]
	fn report_only_settings_never_act(want in 1_i64..100, have in option::of(value())) {
		let policy = ClientPolicy::new(
			None,
			BTreeMap::from([(keys::MAX_ACTIVE_DOWNLOADS, Setting {
				rule: Rule::Equals(Value::Int(want)),
				enforce: Enforce::Report,
			})]),
		);
		let Ok(policy) = policy else {
			prop_assert!(false, "a valid policy is accepted");
			return Ok(());
		};
		let desired = DesiredState { client: Some(policy), ..DesiredState::default() };
		let settings =
			have.map_or_else(Fields::new, |have| fields(&[(keys::MAX_ACTIVE_DOWNLOADS, have)]));
		let live = LiveState {
			client: Some(ClientLive { interface: None, settings }),
			..LiveState::default()
		};

		prop_assert_eq!(evaluate(&desired, &live).actions().count(), 0);
	}

	#[test]
	fn no_credential_survives_masking(before in tree(3), after in tree(3)) {
		let key = ObjectKey::new("sonarr", ObjectKind::Indexer, "1");
		let old = snapshot(1, vec![(key.clone(), before)]);
		let new = snapshot(2, vec![(key.clone(), after)]);
		let mut gone = Snapshot::new(2);
		gone.record_read("sonarr", ObjectKind::Indexer, Completeness::Complete);
		let mut fresh = Snapshot::new(1);
		fresh.record_read("sonarr", ObjectKind::Indexer, Completeness::Complete);

		let shown = format!(
			"{old:?}{new:?}{:?}{:?}{:?}",
			compare(&old, &new, &[]),
			compare(&old, &gone, &[]),
			compare(&fresh, &new, &[]),
		);

		for secret in SECRETS {
			prop_assert!(!shown.contains(secret), "{} leaked in {}", secret, shown);
		}
	}

	#[test]
	fn comparing_a_snapshot_with_itself_finds_nothing(objects in vec(tree(3), 0..5)) {
		let objects: Vec<(ObjectKey, Node)> = objects
			.into_iter()
			.enumerate()
			.map(|(at, object)| {
				(ObjectKey::new("radarr", ObjectKind::QualityProfile, at.to_string()), object)
			})
			.collect();
		let first = snapshot(1, objects.clone());
		let second = snapshot(2, objects);
		prop_assert_eq!(compare(&first, &second, &[]).len(), 0);
	}

	#[test]
	fn a_difference_is_found_unless_octarr_set_every_field(before in tree(2), after in tree(2)) {
		let key = ObjectKey::new("qbittorrent", ObjectKind::ClientPreferences, "preferences");
		let before_shape = before.clone();
		let old = snapshot(1, vec![(key.clone(), before)]);
		let new = snapshot(3, vec![(key.clone(), after.clone())]);

		let changes = compare(&old, &new, &[]);
		prop_assert_eq!(changes.is_empty(), old.get(&key) == new.get(&key));

		// octarr writing every top-level field of a settings object accounts for the change,
		// except under a field whose written value holds a mask: a mask proves nothing
		if let (Node::Map(_), Node::Map(fields)) = (before_shape, after) {
			// Judged in the masked object, since a key or a sibling can make a value a credential
			let shown = Sanitized::new(Node::Map(fields.clone()));
			let masked_tops: BTreeSet<String> = match shown.node() {
				Node::Map(shown) => shown
					.iter()
					.filter(|(_, value)| value.to_string().contains(crate::diagnose::REDACTED))
					.map(|(path, _)| path.clone())
					.collect(),
				_ => BTreeSet::new(),
			};
			let writes = fields
				.into_iter()
				.map(|(path, value)| FieldWrite { path, op: FieldOp::Set(value) })
				.collect();
			let ledger = [OwnWrite {
				key,
				revision: 2,
				outcome: WriteOutcome::Succeeded,
				change: OwnChange::Updated(writes),
			}];
			for change in compare(&old, &new, &ledger) {
				for field in &change.fields {
					let top = field.path.split(['.', '[']).next().unwrap_or_default();
					prop_assert!(
						field.after.is_none() || masked_tops.contains(top),
						"{:?}",
						field
					);
				}
			}
		}
	}

	#[test]
	fn masking_is_idempotent(node in tree(3)) {
		let once = Sanitized::new(node);
		prop_assert_eq!(Sanitized::new(once.node().clone()), once);
	}
}
