use super::*;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A directory of the test's own, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
	/// An empty directory.
	fn new(name: &str) -> Self {
		let dir =
			std::env::temp_dir().join(format!("octarr-config-test-{}-{name}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));

		Self(dir.canonicalize().unwrap_or_else(|e| panic!("{e}")))
	}

	/// A directory that holds the app package at `app` (`.` for the directory itself).
	fn with_app(name: &str, app: &str) -> Self {
		let scratch = Self::new(name);
		let source = scratch.0.join(app).join("src");
		std::fs::create_dir_all(&source).unwrap_or_else(|e| panic!("{e}"));
		std::fs::write(source.join("start.ts"), "").unwrap_or_else(|e| panic!("{e}"));

		scratch
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

fn env(pairs: &[(&str, &str)]) -> Env {
	pairs.iter().copied().collect()
}

fn problems(result: Result<Config, ConfigError>) -> Vec<String> {
	match result {
		Ok(config) => panic!("accepted: {config:?}"),
		Err(error) => error
			.issues
			.into_iter()
			.map(|issue| format!("{}: {}", issue.name, issue.problem))
			.collect(),
	}
}

#[test]
fn has_a_default_for_everything() {
	let scratch = Scratch::with_app("defaults", ".");
	let config = Config::from_env(&env(&[]), &scratch.0).unwrap_or_else(|e| panic!("{e}"));

	assert_eq!(config.http.host, "127.0.0.1");
	assert_eq!(config.http.port, 7575);
	assert_eq!(config.http.public_origin, None);
	assert!(config.http.trust_proxy.is_empty());
	assert_eq!(config.storage.data_dir, scratch.0.join("data"));
	assert_eq!(
		config.storage.database_path,
		scratch.0.join("data/octarr.db")
	);
	assert_eq!(config.storage.backup_dir, scratch.0.join("data/backups"));
	assert_eq!(config.storage.backups_kept, 7);
	assert_eq!(config.metrics.token, None);
	assert_eq!(config.web.port, 7576);
	assert_eq!(config.web.dir, scratch.0);
	assert_eq!(config.web.command, WebCommand::Bun);
	assert_eq!(config.web.startup_timeout, Duration::from_mins(1));
	assert_eq!(config.web.liveness, Liveness::default());
	assert!(!config.actions.rehearsal);
	assert_eq!(config.actions.sentinels, Vec::<std::path::PathBuf>::new());
}

#[test]
fn the_rehearsal_playbooks_are_a_switch_of_1_or_0() {
	let scratch = Scratch::with_app("rehearsal", ".");
	let off = Config::from_env(&env(&[("OCTARR_ACTIONS_REHEARSAL", "0")]), &scratch.0)
		.unwrap_or_else(|e| panic!("{e}"));
	let other = Config::from_env(&env(&[("OCTARR_ACTIONS_REHEARSAL", "yes")]), &scratch.0);

	assert!(!off.actions.rehearsal);
	assert_eq!(
		problems(other),
		["OCTARR_ACTIONS_REHEARSAL: \"yes\" is neither 1 nor 0"]
	);
}

#[cfg(feature = "e2e-rehearsal")]
#[test]
fn the_rehearsal_playbooks_switch_on_in_a_build_that_has_them() {
	let scratch = Scratch::with_app("rehearsal-on", ".");
	let on = Config::from_env(&env(&[("OCTARR_ACTIONS_REHEARSAL", "1")]), &scratch.0)
		.unwrap_or_else(|e| panic!("{e}"));

	assert!(on.actions.rehearsal);
}

#[cfg(not(feature = "e2e-rehearsal"))]
#[test]
fn a_build_without_the_rehearsal_playbooks_refuses_to_switch_them_on() {
	let scratch = Scratch::with_app("rehearsal-refused", ".");
	let on = Config::from_env(&env(&[("OCTARR_ACTIONS_REHEARSAL", "1")]), &scratch.0);

	assert_eq!(
		problems(on),
		[
			"OCTARR_ACTIONS_REHEARSAL: this build has no rehearsal playbooks: they are only in the end-to-end suite's"
		]
	);
}

#[test]
fn the_storage_sentinels_are_paths_separated_by_colons() {
	let scratch = Scratch::with_app("sentinels", ".");
	let config = Config::from_env(
		&env(&[("OCTARR_STORAGE_SENTINELS", "/media/.octarr:data/.mounted::")]),
		&scratch.0,
	)
	.unwrap_or_else(|e| panic!("{e}"));

	assert_eq!(
		config.actions.sentinels,
		[
			std::path::PathBuf::from("/media/.octarr"),
			scratch.0.join("data/.mounted")
		]
	);
}

#[test]
fn reads_every_setting() {
	let scratch = Scratch::with_app("every", "web");
	let config = Config::from_env(
		&env(&[
			("OCTARR_HOST", "0.0.0.0"),
			("OCTARR_PORT", "8080"),
			("OCTARR_DATA_DIR", "/var/lib/octarr"),
			("OCTARR_DATABASE_PATH", "elsewhere/app.db"),
			("OCTARR_BACKUP_DIR", "/backups"),
			("OCTARR_BACKUP_KEEP", "30"),
			("OCTARR_PUBLIC_ORIGIN", "https://octarr.example/some/path"),
			("OCTARR_TRUST_PROXY", "10.0.0.2, fd00::/8"),
			("OCTARR_METRICS_TOKEN", TOKEN),
			("OCTARR_WEB_PORT", "8081"),
			("OCTARR_WEB_DIR", "web"),
			("OCTARR_WEB_COMMAND", "node server.js"),
			("OCTARR_WEB_STARTUP_TIMEOUT_MS", "1500"),
			("OCTARR_WEB_LIVENESS_INTERVAL_MS", "0"),
			("OCTARR_WEB_LIVENESS_TIMEOUT_MS", "250"),
			("OCTARR_WEB_LIVENESS_FAILURES", "7"),
		]),
		&scratch.0,
	)
	.unwrap_or_else(|e| panic!("{e}"));

	assert_eq!(config.http.host, "0.0.0.0");
	assert_eq!(config.http.port, 8080);
	assert_eq!(config.storage.data_dir, PathBuf::from("/var/lib/octarr"));
	assert_eq!(
		config.storage.database_path,
		scratch.0.join("elsewhere/app.db")
	);
	assert_eq!(config.storage.backup_dir, PathBuf::from("/backups"));
	assert_eq!(config.storage.backups_kept, 30);

	let origin = config
		.http
		.public_origin
		.unwrap_or_else(|| panic!("no origin"));
	assert_eq!(origin.as_str(), "https://octarr.example");
	assert!(origin.is_https());

	assert!(config.http.trust_proxy.is_trusted("10.0.0.2"));
	assert!(config.http.trust_proxy.is_trusted("fd00::1"));
	assert_eq!(
		config.metrics.token.as_ref().map(Secret::expose),
		Some(TOKEN)
	);
	assert_eq!(config.web.port, 8081);
	assert_eq!(config.web.dir, scratch.0.join("web"));
	assert_eq!(
		config.web.command,
		WebCommand::Shell("node server.js".to_owned())
	);
	assert_eq!(config.web.startup_timeout, Duration::from_millis(1500));
	assert_eq!(
		config.web.liveness,
		Liveness {
			interval: None,
			timeout: Duration::from_millis(250),
			failures: 7,
		}
	);
}

#[test]
fn an_empty_value_counts_as_unset() {
	let scratch = Scratch::with_app("empty", ".");
	let config = Config::from_env(
		&env(&[
			("OCTARR_PORT", ""),
			("OCTARR_PUBLIC_ORIGIN", ""),
			("OCTARR_METRICS_TOKEN", ""),
			("OCTARR_WEB_COMMAND", ""),
		]),
		&scratch.0,
	)
	.unwrap_or_else(|e| panic!("{e}"));

	assert_eq!(config.http.port, 7575);
	assert_eq!(config.http.public_origin, None);
	assert_eq!(config.metrics.token, None);
	assert_eq!(config.web.command, WebCommand::Bun);
}

#[test]
fn reports_every_problem_together() {
	let scratch = Scratch::with_app("problems", ".");
	let result = Config::from_env(
		&env(&[
			("OCTARR_HOST", "not a host"),
			("OCTARR_PORT", "70000"),
			("OCTARR_PUBLIC_ORIGIN", "ftp://octarr.example"),
			("OCTARR_TRUST_PROXY", "proxy.lan, 10.0.0.0/33"),
			("OCTARR_BACKUP_KEEP", "0"),
			("OCTARR_METRICS_TOKEN", "short"),
			("OCTARR_APPS_KEY", "too-short-to-seal-with"),
			("OCTARR_WEB_PORT", "0"),
			("OCTARR_WEB_DIR", "missing"),
			("OCTARR_WEB_STARTUP_TIMEOUT_MS", "0"),
			("OCTARR_WEB_LIVENESS_INTERVAL_MS", "-1"),
			("OCTARR_WEB_LIVENESS_TIMEOUT_MS", "0"),
			("OCTARR_WEB_LIVENESS_FAILURES", "1.5"),
		]),
		&scratch.0,
	);

	assert_eq!(
		problems(result),
		[
			"OCTARR_HOST: \"not a host\" is not an address or a host name to listen on".to_owned(),
			"OCTARR_PUBLIC_ORIGIN: \"ftp://octarr.example\" must start with http:// or https://"
				.to_owned(),
			"OCTARR_TRUST_PROXY: \"proxy.lan\" is not an IP address or a network such as 10.0.0.0/24"
				.to_owned(),
			"OCTARR_TRUST_PROXY: \"10.0.0.0/33\" has a prefix length that doesn't fit its address"
				.to_owned(),
			"OCTARR_PORT: \"70000\" is not a port number from 1 to 65535".to_owned(),
			"OCTARR_BACKUP_KEEP: \"0\" is not a whole number of at least 1".to_owned(),
			"OCTARR_METRICS_TOKEN: must have at least 32 characters".to_owned(),
			"OCTARR_WEB_PORT: \"0\" is not a port number from 1 to 65535".to_owned(),
			format!(
				"OCTARR_WEB_DIR: \"{}\" is not a directory",
				scratch.0.join("missing").display()
			),
			"OCTARR_WEB_STARTUP_TIMEOUT_MS: \"0\" is not a whole number of at least 1".to_owned(),
			"OCTARR_WEB_LIVENESS_INTERVAL_MS: \"-1\" is not a whole number of at least 0"
				.to_owned(),
			"OCTARR_WEB_LIVENESS_TIMEOUT_MS: \"0\" is not a whole number of at least 1".to_owned(),
			"OCTARR_WEB_LIVENESS_FAILURES: \"1.5\" is not a whole number of at least 1".to_owned(),
			"OCTARR_APPS_KEY: must have at least 32 characters: it seals the credentials of the saved apps"
				.to_owned(),
		]
	);
}

#[test]
fn prints_the_problems_under_one_heading() {
	let error = ConfigError {
		issues: vec![
			Issue {
				name: "OCTARR_PORT",
				problem: "first".to_owned(),
			},
			Issue {
				name: "OCTARR_WEB_PORT",
				problem: "second".to_owned(),
			},
		],
	};

	assert_eq!(
		error.to_string(),
		"Invalid configuration:\nOCTARR_PORT: first\nOCTARR_WEB_PORT: second"
	);
}

#[test]
fn refuses_ports_that_are_not_plain_numbers() {
	let scratch = Scratch::with_app("ports", ".");

	for value in [
		"0",
		"65536",
		"+80",
		" 80",
		"80 ",
		"8e3",
		"0x50",
		"tcp://10.0.0.1:7575",
	] {
		assert_eq!(
			problems(Config::from_env(
				&env(&[("OCTARR_PORT", value)]),
				&scratch.0
			)),
			[format!(
				"OCTARR_PORT: \"{value}\" is not a port number from 1 to 65535"
			)]
		);
	}
}

#[test]
fn the_web_port_must_differ_from_the_public_one() {
	let scratch = Scratch::with_app("same-port", ".");

	assert_eq!(
		problems(Config::from_env(
			&env(&[("OCTARR_PORT", "7576")]),
			&scratch.0
		)),
		["OCTARR_WEB_PORT: must differ from OCTARR_PORT, 7576 is where the engine listens"]
	);
	assert_eq!(
		problems(Config::from_env(
			&env(&[("OCTARR_PORT", "9000"), ("OCTARR_WEB_PORT", "9000")]),
			&scratch.0
		)),
		["OCTARR_WEB_PORT: must differ from OCTARR_PORT, 9000 is where the engine listens"]
	);
}

#[test]
fn refuses_an_origin_that_is_not_a_url() {
	let scratch = Scratch::with_app("origin", ".");

	assert_eq!(
		problems(Config::from_env(
			&env(&[("OCTARR_PUBLIC_ORIGIN", "octarr.example")]),
			&scratch.0
		)),
		["OCTARR_PUBLIC_ORIGIN: \"octarr.example\" is not a URL"]
	);

	let config = Config::from_env(
		&env(&[("OCTARR_PUBLIC_ORIGIN", "http://LOCALHOST:7575/")]),
		&scratch.0,
	)
	.unwrap_or_else(|e| panic!("{e}"));
	let origin = config
		.http
		.public_origin
		.unwrap_or_else(|| panic!("no origin"));

	assert_eq!(origin.as_str(), "http://localhost:7575");
	assert!(!origin.is_https());
}

#[test]
fn finds_the_app_package_from_the_image_the_root_and_the_engine_directory() {
	let image = Scratch::with_app("find-image", ".");
	let root = Scratch::with_app("find-root", "apps/host");
	let repository = Scratch::with_app("find-engine", "apps/host");
	let engine = repository.0.join("engine");
	std::fs::create_dir_all(&engine).unwrap_or_else(|e| panic!("{e}"));

	let dir = |base: &Path| {
		Config::from_env(&env(&[]), base)
			.unwrap_or_else(|e| panic!("{e}"))
			.web
			.dir
	};

	assert_eq!(dir(&image.0), image.0);
	assert_eq!(dir(&root.0), root.0.join("apps/host"));
	assert_eq!(dir(&engine), repository.0.join("apps/host"));
}

#[test]
fn bun_needs_the_app_package_and_another_command_does_not() {
	let scratch = Scratch::new("no-app");

	assert_eq!(
		problems(Config::from_env(&env(&[]), &scratch.0)),
		[
			"OCTARR_WEB_DIR: no src/start.ts in ., apps/host, ../apps/host; set it to the app package"
		]
	);

	let config = Config::from_env(
		&env(&[("OCTARR_WEB_COMMAND", "node server.js")]),
		&scratch.0,
	)
	.unwrap_or_else(|e| panic!("{e}"));

	assert_eq!(config.web.dir, scratch.0);
}

#[test]
fn never_prints_the_token() {
	let scratch = Scratch::with_app("mask", ".");
	let config = Config::from_env(&env(&[("OCTARR_METRICS_TOKEN", TOKEN)]), &scratch.0)
		.unwrap_or_else(|e| panic!("{e}"));

	let printed = format!("{config:?} {config:#?}");
	assert!(!printed.contains(TOKEN), "{printed}");
	assert!(printed.contains("Secret(***)"), "{printed}");

	// A refused token is not echoed either
	let spaced = format!("{TOKEN} with spaces");
	let refused = problems(Config::from_env(
		&env(&[("OCTARR_METRICS_TOKEN", spaced.as_str())]),
		&scratch.0,
	));

	assert_eq!(
		refused,
		[
			"OCTARR_METRICS_TOKEN: must be printable ASCII without spaces, so a scraper can send it in a header"
		]
	);
}

#[test]
fn a_local_process_reaches_the_listener_over_loopback_or_its_one_address() {
	let scratch = Scratch::with_app("local", ".");
	let authority = |host: &str| {
		Config::from_env(
			&env(&[("OCTARR_HOST", host), ("OCTARR_PORT", "8080")]),
			&scratch.0,
		)
		.unwrap_or_else(|e| panic!("{e}"))
		.http
		.local_authority()
	};

	assert_eq!(authority(""), "127.0.0.1:8080");
	assert_eq!(authority("0.0.0.0"), "127.0.0.1:8080");
	assert_eq!(authority("::"), "[::1]:8080");
	assert_eq!(authority("::1"), "[::1]:8080");
	assert_eq!(authority("192.0.2.7"), "192.0.2.7:8080");
	assert_eq!(authority("localhost"), "localhost:8080");
}

#[test]
fn the_setup_code_is_kept_as_a_secret_and_must_be_one_that_can_be_typed() {
	let read = |token: &str| {
		Config::from_env(
			&env(&[
				("OCTARR_SETUP_TOKEN", token),
				("OCTARR_WEB_COMMAND", "true"),
			]),
			Path::new("/srv/octarr"),
		)
	};
	let unset = Config::from_env(
		&env(&[("OCTARR_WEB_COMMAND", "true")]),
		Path::new("/srv/octarr"),
	)
	.unwrap_or_else(|e| panic!("{e}"));

	let config = read("a code with spaces inside").unwrap_or_else(|e| panic!("{e}"));

	assert_eq!(unset.accounts.setup_token, None);
	assert_eq!(
		config.accounts.setup_token.as_ref().map(Secret::expose),
		Some("a code with spaces inside")
	);
	assert!(!format!("{config:?}").contains("spaces inside"));

	for token in [" padded", "padded ", "two\nlines", "tab\tbed"] {
		let problems = problems(read(token));

		assert_eq!(
			problems,
			[
				"OCTARR_SETUP_TOKEN: must not start or end with a space, or hold a control character: it has to be typed into a form"
			]
		);
		// The problem names the rule and never says the value back
		assert!(!problems[0].contains(token.trim()), "{problems:?}");
	}
}

fn dev(settings: &[(&str, &str)], base: &Path) -> Result<Config, ConfigError> {
	Config::from_env_for(&env(settings), base, Launch::Dev)
}

#[cfg(unix)]
#[test]
fn a_setting_refused_for_being_set_is_refused_whatever_its_bytes() {
	use std::os::unix::ffi::OsStringExt as _;

	let env = Env::from_os([
		(OsString::from("OCTARR_WEB_COMMAND"), OsString::from("true")),
		(
			OsString::from("OCTARR_WEB_DEV"),
			OsString::from_vec(vec![0x31, 0xff]),
		),
		// A name that isn't UTF-8 is nobody's setting
		(OsString::from_vec(vec![0x4f, 0xff]), OsString::from("1")),
	]);

	let result = Config::from_env(&env, Path::new("/srv/octarr"));

	assert!(env.is_set("OCTARR_WEB_DEV"));
	assert_eq!(env.get("OCTARR_WEB_DEV"), None);
	assert_eq!(
		problems(result),
		[
			"OCTARR_WEB_DEV: is read by nothing: a development server runs under `octarr dev`, as \
			 `bun run dev` starts it, and `octarr` never loosens anything for one"
		]
	);
}

#[test]
fn development_comes_from_the_launch_and_never_from_a_setting() {
	let command = ("OCTARR_WEB_COMMAND", "true");
	let base = Path::new("/srv/octarr");
	let serve = |settings: &[(&str, &str)]| Config::from_env(&env(settings), base);

	let served = serve(&[command]);
	let switched = serve(&[command, ("OCTARR_WEB_DEV", "1")]);
	let off = serve(&[command, ("OCTARR_WEB_DEV", "0")]);
	// Empty is set too: only `0` says it is off
	let empty = serve(&[command, ("OCTARR_WEB_DEV", "")]);
	let launched = dev(&[command], base);
	let both = dev(&[command, ("OCTARR_WEB_DEV", "1")], base);

	assert!(served.is_ok_and(|config| !config.web.dev));
	// The built app wrapped with the old switch gets nothing loosened, and is told why
	assert_eq!(
		problems(switched),
		[
			"OCTARR_WEB_DEV: is read by nothing: a development server runs under `octarr dev`, as \
			 `bun run dev` starts it, and `octarr` never loosens anything for one"
		]
	);
	assert!(off.is_ok_and(|config| !config.web.dev));
	assert_eq!(
		problems(empty),
		[
			"OCTARR_WEB_DEV: is read by nothing: a development server runs under `octarr dev`, as \
			 `bun run dev` starts it, and `octarr` never loosens anything for one"
		]
	);
	assert!(launched.is_ok_and(|config| config.web.dev));
	assert!(both.is_ok_and(|config| config.web.dev));
}

#[test]
fn development_needs_a_loopback_listener() {
	let read = |host: &str| {
		dev(
			&[
				("OCTARR_WEB_COMMAND", "bun --bun astro dev"),
				("OCTARR_HOST", host),
			],
			Path::new("/srv/octarr"),
		)
	};

	for host in ["127.0.0.1", "127.0.0.2", "::1", "localhost", "LOCALHOST"] {
		assert!(read(host).is_ok_and(|config| config.web.dev), "{host}");
	}

	for host in ["0.0.0.0", "::", "192.168.1.20", "octarr.example"] {
		assert_eq!(
			problems(read(host)),
			[format!(
				"octarr dev: needs OCTARR_HOST to be a loopback address, and it is \"{host}\": a \
				 development server hands its source files to whoever reaches the port, signed in \
				 or not"
			)],
			"{host}"
		);
	}
}

#[test]
fn development_is_refused_behind_a_proxy() {
	let result = dev(
		&[
			("OCTARR_WEB_COMMAND", "bun --bun astro dev"),
			("OCTARR_TRUST_PROXY", "127.0.0.1"),
		],
		Path::new("/srv/octarr"),
	);

	assert_eq!(
		problems(result),
		[
			"octarr dev: can't be set together with OCTARR_TRUST_PROXY: a proxy in front opens the \
			 port, and a development server's source files with it, to whoever reaches the proxy"
		]
	);
}

#[test]
fn development_is_refused_for_the_built_app() {
	let scratch = Scratch::with_app("dev-release", ".");
	let refusal = "octarr dev: is for a development server, and the web process is the built app \
	               (bun src/start.ts), which has no modules to open: set OCTARR_WEB_COMMAND to the \
	               development server's, as `bun run dev` does, or run `octarr`";

	// The default command, and the same one spelled out
	let default = dev(&[], &scratch.0);
	let spelled = dev(
		&[("OCTARR_WEB_COMMAND", " bun   src/start.ts ")],
		&scratch.0,
	);
	// Served, both are what a release runs
	let release = Config::from_env(&env(&[]), &scratch.0);

	assert_eq!(problems(default), [refusal]);
	assert_eq!(problems(spelled), [refusal]);
	assert!(release.is_ok_and(|config| !config.web.dev && config.web.command.is_release()));
}

#[test]
fn every_problem_of_development_is_reported_together() {
	let scratch = Scratch::with_app("dev-all", ".");
	let result = dev(
		&[
			("OCTARR_HOST", "0.0.0.0"),
			("OCTARR_TRUST_PROXY", "10.0.0.0/8"),
		],
		&scratch.0,
	);

	let found = problems(result);

	assert_eq!(found.len(), 3, "{found:?}");
	assert!(found.iter().all(|line| line.starts_with("octarr dev: ")));
}

#[test]
fn notifications_take_a_topic_a_zone_and_a_digest_hour() {
	let scratch = Scratch::with_app("notify", ".");
	let defaults = Config::from_env(&env(&[]), &scratch.0).unwrap_or_else(|e| panic!("{e}"));
	let set = Config::from_env(
		&env(&[
			("OCTARR_NOTIFY_TOPIC", "octarr-alerts_1"),
			("OCTARR_NOTIFY_TIMEZONE", "Europe/Berlin"),
			("OCTARR_NOTIFY_DIGEST_HOUR", "18"),
		]),
		&scratch.0,
	)
	.unwrap_or_else(|e| panic!("{e}"));
	let wrong = Config::from_env(
		&env(&[
			("OCTARR_NOTIFY_TOPIC", "a/b"),
			("OCTARR_NOTIFY_TIMEZONE", " "),
			("OCTARR_NOTIFY_DIGEST_HOUR", "24"),
		]),
		&scratch.0,
	);

	assert_eq!(defaults.notify, Notify::default());
	assert_eq!(defaults.notify.digest_hour, 9);
	assert_eq!(set.notify.topic.as_deref(), Some("octarr-alerts_1"));
	assert_eq!(set.notify.timezone.as_deref(), Some("Europe/Berlin"));
	assert_eq!(set.notify.digest_hour, 18);
	assert_eq!(
		problems(wrong),
		[
			"OCTARR_NOTIFY_TOPIC: is not 1 to 64 letters, digits, dashes and underscores",
			"OCTARR_NOTIFY_TIMEZONE: names no time zone",
			"OCTARR_NOTIFY_DIGEST_HOUR: \"24\" is not an hour from 0 to 23",
		]
	);
}
