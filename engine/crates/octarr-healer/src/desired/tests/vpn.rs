//! The VPN interface type and the bound-interface rule.

use super::*;

#[test]
fn accepts_only_tun0() {
	assert_eq!(VpnInterface::new("tun0"), Ok(VpnInterface::TUN0));
	assert_eq!(VpnInterface::TUN0.as_str(), "tun0");
	assert_eq!(VpnInterface::TUN0.to_string(), "tun0");
	assert!(VpnInterface::is_vpn_name("tun0"));
}

#[test]
fn refuses_everything_else() {
	let refused = [
		"", " ", "tun", "wg", "eth0", "ens18", "enp3s0", "lo", "wlan0", "docker0", "br-1", "tun1",
		"tun42", "wg0", "wg1", "tun0 ", " tun0", "tun 0", "tun\t0", "tun0\n", "TUN0", "Tun0",
		"tun*", "wg*", "*", "tun-0", "tun_0", "tun0a", "tuna", "tun01", "tun00", "tun٠", "tun０",
		"any", "0.0.0.0",
	];
	for name in refused {
		assert_eq!(
			VpnInterface::new(name),
			Err(NotAVpnInterface(name.to_owned())),
			"{name:?} is not tun0"
		);
		assert!(!VpnInterface::is_vpn_name(name));
	}
}

#[test]
fn parses_and_explains_the_refusal() {
	assert_eq!("tun0".parse::<VpnInterface>(), Ok(VpnInterface::TUN0));
	assert!("wg3".parse::<VpnInterface>().is_err());
	assert!(
		NotAVpnInterface("eth0".to_owned())
			.to_string()
			.contains("tun0")
	);
}

#[test]
fn a_document_naming_anything_but_tun0_is_refused() {
	for name in ["eth0", "lo", "", "tun*", "ens18", " tun0", "wg0", "tun1"] {
		let document = format!(
			"[qbittorrent.preferences]\ncurrent_network_interface = {{ want = {name:?}, enforce = true }}"
		);
		assert_eq!(
			problems(&document),
			[(
				"qbittorrent.preferences.current_network_interface".to_owned(),
				Problem::NotAVpnInterface(name.to_owned()),
			)]
		);
	}
}

#[test]
fn the_interface_rule_refuses_if_unset_and_lists() {
	let found = problems(
		r#"qbittorrent.preferences.current_network_interface = { want = "tun0", enforce = "if_unset" }"#,
	);
	assert_eq!(found[0].1, Problem::IfUnsetOnInterface);

	let found = problems(
		r#"qbittorrent.preferences.current_network_interface = { want_contains = ["tun0"], enforce = true }"#,
	);
	assert_eq!(found[0].1, Problem::ContainsNotAList);

	let found = problems(
		r"qbittorrent.preferences.current_network_interface = { want = 0, enforce = true }",
	);
	assert!(matches!(found[0].1, Problem::WrongType { .. }));
}

#[test]
fn a_client_on_the_host_interface_is_set_back_to_the_tunnel() {
	let desired = full();
	let live = LiveState {
		client: Some(ClientLive {
			interface: Some("eth0".to_owned()),
			settings: Fields::new(),
		}),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	let finding = report
		.findings
		.iter()
		.find(|finding| finding.key == keys::NETWORK_INTERFACE);
	let Some(finding) = finding else {
		panic!("the interface drifted: {report:?}");
	};
	assert_eq!(finding.cause, crate::cause::Cause::WrongInterface);
	assert_eq!(finding.before, Some(text("eth0")));
	assert_eq!(finding.after, Some(text("tun0")));
	let Remedy::Enforce(action) = &finding.remedy else {
		panic!("the interface is enforced");
	};
	assert_eq!(action.class, crate::diagnose::ActionClass::A1);
	assert_eq!(action.write, Write::BindInterface(VpnInterface::TUN0));
	assert_eq!(
		finding.diff(),
		r#"download client › current_network_interface: "eth0" → "tun0""#
	);
}

#[test]
fn an_unbound_client_is_bound_and_a_bound_one_is_left_alone() {
	let desired = parse(
		r#"qbittorrent.preferences.current_network_interface = { want = "tun0", enforce = true }"#,
	);
	for unbound in [None, Some(String::new()), Some("  ".to_owned())] {
		let live = LiveState {
			client: Some(ClientLive {
				interface: unbound,
				settings: Fields::new(),
			}),
			..LiveState::default()
		};
		let report = evaluate(&desired, &live);
		assert_eq!(report.findings.len(), 1);
		assert_eq!(report.findings[0].before, None);
	}

	let live = LiveState {
		client: Some(ClientLive {
			interface: Some("tun0".to_owned()),
			settings: Fields::new(),
		}),
		..LiveState::default()
	};
	assert_eq!(evaluate(&desired, &live).findings.len(), 0);
}

#[test]
fn a_report_only_interface_rule_recommends_and_writes_nothing() {
	let desired = parse(
		r#"qbittorrent.preferences.current_network_interface = { want = "tun0", enforce = false }"#,
	);
	let live = LiveState {
		client: Some(ClientLive {
			interface: Some("eth0".to_owned()),
			settings: Fields::new(),
		}),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	assert_eq!(report.actions().count(), 0);
	assert_eq!(
		report.findings[0].remedy,
		Remedy::Recommend(Write::BindInterface(VpnInterface::TUN0))
	);
}

#[test]
fn a_generic_setting_never_touches_the_interface() {
	// The interface key in the client's other settings is not a rule octarr reads
	let desired = full();
	let live = LiveState {
		client: Some(ClientLive {
			interface: Some("tun0".to_owned()),
			settings: fields(&[(keys::NETWORK_INTERFACE, text("eth0"))]),
		}),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	assert!(report.writes().all(|write| !matches!(
		write,
		Write::Set { key, .. } if keys::is_interface_key(key)
	)));
	assert!(
		report
			.writes()
			.all(|write| !matches!(write, Write::BindInterface(_)))
	);
}

#[test]
fn a_client_policy_built_in_code_cannot_carry_an_interface_setting() {
	let eth0 = Setting {
		rule: Rule::Equals(text("eth0")),
		enforce: Enforce::Always,
	};
	for key in [
		keys::NETWORK_INTERFACE,
		"current_interface_address",
		"bind_interface",
		"network_interface",
		"unknown_key",
	] {
		let built = ClientPolicy::new(None, BTreeMap::from([(key, eth0.clone())]));
		assert_eq!(
			built,
			Err(Problem::NotAClientSetting(key.to_owned())),
			"{key}"
		);
	}

	// A known key with a value it does not take is refused too
	let built = ClientPolicy::new(
		None,
		BTreeMap::from([(
			keys::MAX_ACTIVE_DOWNLOADS,
			Setting {
				rule: Rule::Equals(text("eth0")),
				enforce: Enforce::Always,
			},
		)]),
	);
	assert!(matches!(built, Err(Problem::WrongType { .. })));

	let built = ClientPolicy::new(
		Some(InterfaceRule {
			want: VpnInterface::TUN0,
			enforce: true,
		}),
		BTreeMap::from([(
			keys::MAX_ACTIVE_DOWNLOADS,
			Setting {
				rule: Rule::Equals(Value::Int(4)),
				enforce: Enforce::Always,
			},
		)]),
	);
	let Ok(policy) = built else {
		panic!("an ordinary policy is accepted");
	};
	assert_eq!(policy.settings().len(), 1);
	assert_eq!(
		policy.interface().map(|rule| rule.want),
		Some(VpnInterface::TUN0)
	);
}

#[test]
fn an_interface_key_among_other_settings_is_never_planned() {
	// A desired state built in code with an interface key on another subject still writes
	// nothing to it
	let mut desired = DesiredState::default();
	desired.arrs.insert(
		ArrKind::Sonarr,
		ArrPolicy {
			settings: BTreeMap::from([(
				keys::NETWORK_INTERFACE,
				Setting {
					rule: Rule::Equals(text("eth0")),
					enforce: Enforce::Always,
				},
			)]),
			..ArrPolicy::default()
		},
	);
	desired.libraries.insert(
		Selector::All,
		BTreeMap::from([(
			"BindInterface".to_owned(),
			Setting {
				rule: Rule::Equals(text("eth0")),
				enforce: Enforce::Always,
			},
		)]),
	);
	let live = LiveState {
		arrs: BTreeMap::from([(
			ArrKind::Sonarr,
			ArrLive {
				settings: fields(&[(keys::RECYCLE_BIN, text("/srv/x"))]),
				..ArrLive::default()
			},
		)]),
		jellyfin: Some(JellyfinLive {
			libraries: BTreeMap::from([("Films".to_owned(), Fields::new())]),
			users: BTreeMap::new(),
		}),
		..LiveState::default()
	};

	let report = evaluate(&desired, &live);

	assert_eq!(report.writes().count(), 0, "{report:#?}");
}
