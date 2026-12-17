use std::fs;

use super::*;
use crate::db::testing::{TempDir, err, ok};

const SERVICES: [&str; 2] = ["healer", "downloads"];

fn write(dir: &TempDir, name: &str, text: &str) {
	ok(fs::write(dir.path().join(name), text));
}

fn env() -> Env {
	[
		("SONARR_API_KEY", "sonarr-key-1234"),
		("RADARR_API_KEY", "radarr-key-5678"),
		("TRANSMISSION_PASSWORD", "transmission-pass-9"),
		("OCTARR_SETUP_TOKEN", "setup"),
	]
	.into_iter()
	.collect()
}

fn load(dir: &TempDir) -> Result<AppsConfig, FilesError> {
	AppsConfig::load(Some(dir.path()), &env(), &SERVICES)
}

fn messages(error: &FilesError) -> Vec<String> {
	error.problems.iter().map(ToString::to_string).collect()
}

const SONARR: &str = r#"
[[apps]]
kind = "sonarr"
name = "sonarr"
url = "http://sonarr.example:8989/"
key_env = "SONARR_API_KEY"
"#;

#[test]
fn no_directory_set_and_a_missing_directory_are_no_apps() {
	let unset = ok(AppsConfig::load(None, &env(), &SERVICES));
	let dir = TempDir::new();
	let missing = ok(AppsConfig::load(
		Some(&dir.path().join("nowhere")),
		&env(),
		&SERVICES,
	));

	assert!(unset.apps.is_empty() && unset.dir.is_none());
	assert!(missing.apps.is_empty() && !missing.found);
	assert!(missing.describe().contains("does not exist"));
	assert_eq!(unset.hash(), missing.hash());
}

#[test]
fn every_toml_file_is_read_in_order_and_the_apps_are_merged() {
	let dir = TempDir::new();
	write(
		&dir,
		"20-radarr.toml",
		&SONARR
			.replace("sonarr", "radarr")
			.replace("SONARR", "RADARR"),
	);
	write(&dir, "10-sonarr.toml", SONARR);
	write(
		&dir,
		"30-services.toml",
		"[services]\ndisabled = [\"downloads\"]\n",
	);
	write(&dir, ".hidden.toml", "not toml at all [");
	write(&dir, "notes.txt", "not toml at all [");

	let config = ok(load(&dir));

	assert_eq!(
		config.files,
		["10-sonarr.toml", "20-radarr.toml", "30-services.toml"]
	);
	assert_eq!(
		config
			.apps
			.iter()
			.map(|app| (
				app.kind,
				app.name.as_str(),
				app.url.as_str(),
				app.declared_in()
			))
			.collect::<Vec<_>>(),
		[
			(
				Kind::Radarr,
				"radarr",
				"http://radarr.example:8989",
				"20-radarr.toml"
			),
			(
				Kind::Sonarr,
				"sonarr",
				"http://sonarr.example:8989",
				"10-sonarr.toml"
			),
		]
	);
	assert_eq!(
		config.apps[1].credential,
		Credential::Key(Secret::new("sonarr-key-1234".to_owned()))
	);
	assert!(config.disabled.contains("downloads"));
}

#[test]
fn a_credential_cannot_come_from_a_variable_the_web_process_is_given() {
	let dir = TempDir::new();
	write(
		&dir,
		"wrong.toml",
		r#"
[[apps]]
kind = "sonarr"
name = "series"
url = "http://series.example"
key_env = "LC_ALL"

[[apps]]
kind = "radarr"
name = "films"
url = "http://films.example"
key_env = "HOME"
"#,
	);

	let error = err(load(&dir));

	assert_eq!(
		messages(&error),
		[
			"wrong.toml: app \"series\": key_env names LC_ALL, which octarr hands to its web process: an app's credential has a variable of its own",
			"wrong.toml: app \"films\": key_env names HOME, which octarr hands to its web process: an app's credential has a variable of its own",
		]
	);
}

#[test]
fn every_problem_is_reported_at_once_with_its_file() {
	let dir = TempDir::new();
	write(
		&dir,
		"a.toml",
		r#"
[[apps]]
kind = "sonarr"
name = "Sonarr!"
url = "ftp://sonarr.example"

[[apps]]
kind = "plex"
name = "plex"
url = "http://plex.example"

[[apps]]
kind = "radarr"
name = "radarr"
url = "http://radarr.example"
key_env = "MISSING_KEY"
colour = "blue"

[services]
disabled = ["healer", "nonesuch"]
"#,
	);
	write(&dir, "b.toml", "[services]\ndisabled = []\n");
	write(&dir, "c.toml", "[[apps]]\nkind = \"sonarr\"\n= broken\n");

	let error = err(load(&dir));

	assert_eq!(
		messages(&error),
		[
			"a.toml: apps entry 1: a name is a lower-case letter, then up to 31 lower-case letters, digits and dashes",
			"a.toml: apps entry 1: url must start with http:// or https://",
			"a.toml: apps entry 1: Sonarr needs its API key: name the environment variable it is in with key_env",
			"a.toml: app \"plex\": kind \"plex\" is not one octarr knows: bazarr, flaresolverr, gluetun, jellyfin, ntfy, prowlarr, qbittorrent, radarr, seerr, sonarr, transmission",
			"a.toml: app \"radarr\": unknown setting \"colour\"; an app takes kind, name, url, key_env, username, password_env",
			"a.toml: app \"radarr\": key_env names MISSING_KEY, which is not set (or is empty)",
			"a.toml: services.disabled names \"nonesuch\", and there is no such service; there are: healer, downloads",
			"b.toml: services.disabled is set in a.toml too: set it in one file",
			"c.toml: not valid TOML at line 3: unquoted keys cannot be empty, expected letters, numbers, `-`, `_`",
		]
	);
	assert_eq!(error.files, ["a.toml", "b.toml", "c.toml"]);
}

#[test]
fn two_apps_with_one_name_are_refused_even_across_files() {
	let dir = TempDir::new();
	write(&dir, "a.toml", SONARR);
	write(&dir, "b.toml", SONARR);

	let error = err(load(&dir));

	assert_eq!(
		messages(&error),
		["b.toml: two apps are named \"sonarr\" (the other is in a.toml): a name is unique"]
	);
}

#[test]
fn a_secret_in_a_file_is_refused_and_never_repeated() {
	let dir = TempDir::new();
	write(
		&dir,
		"apps.toml",
		r#"
[[apps]]
kind = "sonarr"
name = "sonarr"
url = "http://admin:hunter2-in-url@sonarr.example"
api_key = "hunter2-in-key"

[[apps]]
kind = "radarr"
name = "radarr"
url = "http://radarr.example/?apikey=hunter2-in-query"
key_env = "hunter2-as-name"

[[apps]]
kind = "transmission"
name = "transmission"
url = "http://transmission.example"
username = "octarr"
password = "hunter2-as-password"
"#,
	);
	write(&dir, "broken.toml", "key = \"hunter2-broken\nmore");

	let error = err(load(&dir));
	let text = error.to_string();

	assert!(!text.contains("hunter2"), "{text}");
	assert_eq!(
		messages(&error),
		[
			"apps.toml: app \"sonarr\": \"api_key\" holds a secret, and a secret never goes in a file: put it in an environment variable and name that variable with key_env",
			"apps.toml: app \"sonarr\": url holds a user or a password, and a secret never goes in a file: use username and password_env",
			"apps.toml: app \"sonarr\": Sonarr needs its API key: name the environment variable it is in with key_env",
			"apps.toml: app \"radarr\": url must not hold a query or a fragment; a key in a query belongs in key_env",
			"apps.toml: app \"radarr\": key_env names an environment variable, in capitals, digits and underscores, such as SONARR_API_KEY",
			"apps.toml: app \"transmission\": \"password\" holds a secret, and a secret never goes in a file: put it in an environment variable and name that variable with password_env",
			"apps.toml: app \"transmission\": give both username and password_env, or neither",
			"broken.toml: not valid TOML at line 2: key with no value, expected `=`",
		]
	);
}

#[test]
fn a_credential_takes_the_shape_its_kind_allows() {
	let dir = TempDir::new();
	write(
		&dir,
		"apps.toml",
		r#"
[[apps]]
kind = "flaresolverr"
name = "flaresolverr"
url = "http://flaresolverr.example"

[[apps]]
kind = "transmission"
name = "transmission"
url = "http://transmission.example"
username = "octarr"
password_env = "TRANSMISSION_PASSWORD"

[[apps]]
kind = "gluetun"
name = "gluetun"
url = "http://gluetun.example"
"#,
	);
	write(
		&dir,
		"wrong.toml",
		r#"
[[apps]]
kind = "flaresolverr"
name = "solver"
url = "http://solver.example"
key_env = "SONARR_API_KEY"

[[apps]]
kind = "transmission"
name = "torrents"
url = "http://torrents.example"
key_env = "SONARR_API_KEY"

[[apps]]
kind = "sonarr"
name = "series"
url = "http://series.example"
key_env = "OCTARR_SETUP_TOKEN"
"#,
	);

	let error = err(load(&dir));

	assert_eq!(
		messages(&error),
		[
			"wrong.toml: app \"solver\": FlareSolverr takes no credential",
			"wrong.toml: app \"torrents\": Transmission takes a user and a password (username and password_env), not a key",
			"wrong.toml: app \"series\": key_env names OCTARR_SETUP_TOKEN, one of octarr's own settings: an app's credential has a variable of its own",
		]
	);

	ok(fs::remove_file(dir.path().join("wrong.toml")));
	let config = ok(load(&dir));

	assert_eq!(
		config
			.apps
			.iter()
			.map(|app| app.credential.clone())
			.collect::<Vec<_>>(),
		[
			Credential::None,
			Credential::None,
			Credential::Login {
				username: "octarr".to_owned(),
				password: Secret::new("transmission-pass-9".to_owned()),
			},
		]
	);
}

#[test]
fn the_hash_follows_the_shape_and_not_the_secrets() {
	let dir = TempDir::new();
	write(&dir, "apps.toml", SONARR);
	let first = ok(load(&dir));
	let other_value: Env = [("SONARR_API_KEY", "another-key")].into_iter().collect();
	let same = ok(AppsConfig::load(Some(dir.path()), &other_value, &SERVICES));

	write(
		&dir,
		"apps.toml",
		&SONARR.replace(
			"key_env = \"SONARR_API_KEY\"",
			"key_env = \"RADARR_API_KEY\"",
		),
	);
	let renamed = ok(load(&dir));

	assert_eq!(first.hash().len(), 64);
	assert_eq!(first.hash(), same.hash());
	assert_ne!(first.hash(), renamed.hash());
	assert_eq!(first.short_hash(), &first.hash()[..12]);
}

#[test]
fn what_check_prints_names_variables_and_never_values() {
	let dir = TempDir::new();
	write(&dir, "apps.toml", SONARR);
	let config = ok(load(&dir));
	let text = config.describe();
	let debug = format!("{config:?}");

	assert!(
		text.contains(
			"sonarr (sonarr) at http://sonarr.example:8989: key from SONARR_API_KEY (***), in apps.toml"
		),
		"{text}"
	);
	assert!(!text.contains("sonarr-key-1234"));
	assert!(!debug.contains("sonarr-key-1234"), "{debug}");
}

#[test]
fn a_change_to_a_file_changes_the_fingerprint() {
	let dir = TempDir::new();
	let missing = fingerprint(&dir.path().join("nowhere"));
	write(&dir, "apps.toml", SONARR);
	let first = fingerprint(dir.path());
	write(&dir, "apps.toml", &format!("{SONARR}\n"));
	let longer = fingerprint(dir.path());
	write(&dir, "more.toml", "");
	let more = fingerprint(dir.path());

	assert!(missing.is_none());
	assert!(first.is_some());
	assert_ne!(first, longer);
	assert_ne!(longer, more);
}

#[test]
fn every_kind_has_a_snippet_that_loads() {
	let dir = TempDir::new();
	let everything: Env = Kind::ALL
		.iter()
		.flat_map(|kind| {
			let upper = kind.as_str().to_ascii_uppercase();
			[
				(format!("{upper}_API_KEY"), "key".to_owned()),
				(format!("{upper}_TOKEN"), "token".to_owned()),
				(format!("{upper}_PASSWORD"), "password".to_owned()),
			]
		})
		.collect();
	let text: String = Kind::ALL.iter().map(|kind| snippet(*kind) + "\n").collect();
	write(&dir, "apps.toml", &text);

	let config = ok(AppsConfig::load(Some(dir.path()), &everything, &SERVICES));

	assert_eq!(config.apps.len(), Kind::ALL.len());
}

#[test]
fn a_link_is_followed_only_inside_the_directory() {
	let dir = TempDir::new();
	let outside = TempDir::new();
	// As an orchestrator mounts a volume: each file a link into a directory of the volume's own
	ok(fs::create_dir(dir.path().join("..2026_12_14")));
	write(&dir, "..2026_12_14/10-sonarr.toml", SONARR);
	ok(std::os::unix::fs::symlink(
		"..2026_12_14",
		dir.path().join("..data"),
	));
	ok(std::os::unix::fs::symlink(
		"..data/10-sonarr.toml",
		dir.path().join("10-sonarr.toml"),
	));
	ok(fs::write(
		outside.path().join("radarr.toml"),
		SONARR
			.replace("sonarr", "radarr")
			.replace("SONARR", "RADARR"),
	));
	ok(std::os::unix::fs::symlink(
		outside.path().join("radarr.toml"),
		dir.path().join("20-radarr.toml"),
	));
	ok(std::os::unix::fs::symlink(
		"gone.toml",
		dir.path().join("30-gone.toml"),
	));

	let refused = err(load(&dir));

	assert_eq!(
		messages(&refused),
		[
			"20-radarr.toml: it is a link that leads outside the config directory",
			"30-gone.toml: it is a link that leads nowhere",
		]
	);

	ok(fs::remove_file(dir.path().join("20-radarr.toml")));
	ok(fs::remove_file(dir.path().join("30-gone.toml")));
	let config = ok(load(&dir));

	assert_eq!(config.files, ["10-sonarr.toml"]);
	assert_eq!(config.apps.len(), 1);
}

#[test]
fn a_toml_entry_that_is_not_a_regular_file_is_a_problem_and_does_not_stall_the_reading() {
	let dir = TempDir::new();
	write(&dir, "10-sonarr.toml", SONARR);
	ok(fs::create_dir(dir.path().join("nested.toml")));
	// Opened for reading the usual way, a pipe with no writer would block until one came
	ok(nix::unistd::mkfifo(
		&dir.path().join("pipe.toml"),
		Mode::S_IRUSR | Mode::S_IWUSR,
	));

	let refused = err(load(&dir));

	assert_eq!(
		messages(&refused),
		[
			"nested.toml: it is not a regular file",
			"pipe.toml: it is not a regular file",
		]
	);
}

fn key(value: &str) -> Credential {
	Credential::Key(Secret::new(value.to_owned()))
}

#[test]
fn a_saved_app_joins_the_apps_of_the_files_and_changes_the_hash() {
	let dir = TempDir::new();
	write(&dir, "10-sonarr.toml", SONARR);
	let files = ok(load(&dir));
	let before = files.hash().to_owned();
	let radarr = ok(saved(
		Kind::Radarr,
		"radarr",
		"http://radarr.example:7878/",
		key("radarr-key"),
	));

	let (config, left_out) = files.with_saved(vec![radarr]);
	let names: Vec<&str> = config.apps.iter().map(|app| app.name.as_str()).collect();
	let saved_one = config.apps.iter().find(|app| app.name == "radarr");

	assert_eq!(names, ["radarr", "sonarr"]);
	assert_eq!(left_out, []);
	assert_ne!(config.hash(), before);
	assert_eq!(
		saved_one.map(|app| (app.url.as_str(), &app.source, app.declared_in())),
		Some((
			"http://radarr.example:7878",
			&CredentialSource::Saved,
			"the Apps page"
		))
	);
	assert!(
		config
			.describe()
			.contains("credential saved on the Apps page (***), in the Apps page")
	);
	assert!(!config.describe().contains("radarr-key"));
}

#[test]
fn a_saved_app_with_the_name_of_a_file_app_is_left_out_and_the_file_app_runs() {
	let dir = TempDir::new();
	write(&dir, "10-sonarr.toml", SONARR);
	let twin = ok(saved(
		Kind::Sonarr,
		"sonarr",
		"http://other.example:8989",
		key("other-key"),
	));

	let (config, left_out) = ok(load(&dir)).with_saved(vec![twin]);
	let running: Vec<(&str, &str)> = config
		.apps
		.iter()
		.map(|app| (app.name.as_str(), app.url.as_str()))
		.collect();

	assert_eq!(running, [("sonarr", "http://sonarr.example:8989")]);
	assert_eq!(
		left_out.iter().map(ToString::to_string).collect::<Vec<_>>(),
		[
			"app \"sonarr\" is saved on the Apps page and declared in 10-sonarr.toml too: the declared one runs, the saved one is left out"
		]
	);
}

#[test]
fn a_saved_app_is_checked_by_the_rules_of_its_kind_and_no_problem_repeats_a_value() {
	let login = || Credential::Login {
		username: "octarr".to_owned(),
		password: Secret::new("the-password".to_owned()),
	};
	let refused = [
		saved(Kind::Sonarr, "Sonarr", "http://sonarr.example", key("k")),
		saved(Kind::Sonarr, "sonarr", "sonarr example", key("k")),
		saved(Kind::Sonarr, "sonarr", "ftp://sonarr.example", key("k")),
		saved(
			Kind::Sonarr,
			"sonarr",
			"http://u:the-password@sonarr.example",
			key("k"),
		),
		saved(
			Kind::Sonarr,
			"sonarr",
			"http://sonarr.example?apikey=the-key",
			key("k"),
		),
		saved(
			Kind::Sonarr,
			"sonarr",
			"http://sonarr.example",
			Credential::None,
		),
		saved(Kind::Sonarr, "sonarr", "http://sonarr.example", key("")),
		saved(Kind::Sonarr, "sonarr", "http://sonarr.example", login()),
		saved(
			Kind::FlareSolverr,
			"solver",
			"http://solver.example",
			key("k"),
		),
		saved(
			Kind::Transmission,
			"daemon",
			"http://daemon.example",
			key("k"),
		),
		saved(
			Kind::Transmission,
			"daemon",
			"http://daemon.example",
			Credential::Login {
				username: "a:b".to_owned(),
				password: Secret::new("the-password".to_owned()),
			},
		),
	]
	.map(err);

	assert_eq!(
		refused,
		[
			"A name is a lower-case letter, then up to 31 lower-case letters, digits and dashes.",
			"The address is not a URL, such as http://sonarr.example:8989.",
			"The address must start with http:// or https://.",
			"The address holds a user or a password: they go in the fields for them.",
			"The address must not hold a query or a fragment.",
			"Sonarr needs its API key.",
			"The key is empty.",
			"Sonarr takes an API key, not a user and a password.",
			"FlareSolverr takes no credential.",
			"Transmission takes a user and a password, not a key.",
			"The user name must not be empty or hold a colon.",
		]
	);
	assert!(
		refused
			.iter()
			.all(|problem| !problem.contains("the-password") && !problem.contains("the-key"))
	);
}

#[test]
fn a_saved_app_may_leave_out_a_credential_its_kind_can_do_without() {
	let open = [
		saved(
			Kind::FlareSolverr,
			"solver",
			"http://solver.example",
			Credential::None,
		),
		saved(
			Kind::Gluetun,
			"vpn",
			"http://vpn.example:8000",
			Credential::None,
		),
		saved(
			Kind::Transmission,
			"daemon",
			"http://daemon.example",
			Credential::None,
		),
		saved(
			Kind::Ntfy,
			"phone",
			"https://ntfy.example",
			Credential::None,
		),
	]
	.map(ok);

	assert!(
		open.iter()
			.all(|app| app.source == CredentialSource::None && app.file.is_none())
	);
	assert_eq!(Asks::of(Kind::Sonarr), Asks::Key);
	assert_eq!(Asks::of(Kind::Transmission), Asks::OptionalLogin);
	assert_eq!(Asks::of(Kind::Ntfy), Asks::KeyOrLogin);
}
