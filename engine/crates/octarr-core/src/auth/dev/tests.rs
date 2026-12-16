use super::*;
use crate::auth::testing::Checkout;

/// Every path of `paths` that `dev` answers the other way than `opens` says.
fn wrong<'a>(dev: &DevServer, opens: bool, paths: &'a [String]) -> Vec<&'a str> {
	paths
		.iter()
		.map(String::as_str)
		.filter(|path| dev.opens(path) != opens)
		.collect()
}

/// Whether the permissions set on `path`, or on a folder above it, keep this user out of it.
/// They don't keep root out, which is who runs the tests in some containers.
fn denies(path: &Path) -> bool {
	let opened = if path.is_dir() || path.extension().is_none() {
		std::fs::metadata(path).map(|_| ())
	} else {
		std::fs::File::open(path).map(|_| ())
	};

	opened.is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
}

fn owned(paths: &[&str]) -> Vec<String> {
	paths.iter().map(|&path| path.to_owned()).collect()
}

#[test]
fn what_the_sign_in_and_set_up_pages_are_made_of_passes() {
	let checkout = Checkout::new();
	let modules = [
		owned(&[
			// By a name of the server's own
			"/@vite/client",
			"/@id/__x00__astro:toolbar:internal",
			"/@id/astro/runtime/client/dev-toolbar/entrypoint.js",
			// By a path under the directory the server runs in
			"/src/main.css",
			"/src/lib/passkey-json.ts",
			"/node_modules/.vite/deps/valibot.js",
			// By a module's name that is such a path
			"/@id/src/main.css",
			"/@id/node_modules/.vite/deps/valibot.js",
			// Through the link to the package the app depends on, into its source
			"/node_modules/@octarr/ui/src/components/field/field.astro",
		]),
		// By their place on the disk
		vec![
			checkout.placed("packages/app/src/main.css"),
			checkout.placed("packages/ui/src/components/field/field.astro"),
			checkout.placed(
				"node_modules/.bun/astro@7.5.1/node_modules/astro/dist/runtime/client/idle.js",
			),
			checkout.placed("packages/app/node_modules/.vite/deps/valibot.js"),
		],
	]
	.concat();

	assert_eq!(wrong(&checkout.dev(), true, &modules), Vec::<&str>::new());
}

#[test]
fn a_file_that_is_no_module_passes_by_no_name() {
	let checkout = Checkout::new();
	let not_modules = [
		owned(&[
			// A module's name, tried as a path under the directory the server runs in
			"/@id/package.json",
			"/@id/astro.config.ts",
			"/@id/README.md",
			"/@id/data/notes.txt",
			"/@id/data/octarr.db",
			// A name like the server's own that is none of them
			"/@id/__x00__package.json",
			"/@id/__x00__data/notes.txt",
			"/@id/__x00__astro:toolbar:internal/x",
			"/@id/astro:scripts/page.js",
			"/@id/astro/runtime/client/dev-toolbar",
			"/@vite/package.json",
			"/@vite/client/x",
			"/@vite/",
			"/@vite-plugin-checker-runtime",
			// A link in a source directory that leads out of every source directory
			"/node_modules/@octarr/ui/package.json",
			"/node_modules/app/package.json",
			"/node_modules/app/astro.config.ts",
			"/node_modules/app/data/notes.txt",
			"/@id/node_modules/app/data/notes.txt",
			// What is no file: a directory, a file that isn't there, a file with a slash after
			"/src",
			"/src/",
			"/src/lib",
			"/src/lib/",
			"/src/main.css/",
			"/src/missing.ts",
			"/node_modules/",
			"/@fs/",
			"/@id/",
			// And what is no path of a development server's at all
			"/",
			"/settings/account",
			"/data/notes.txt",
			"/package.json",
		]),
		vec![
			checkout.placed("package.json"),
			checkout.placed(".env"),
			checkout.placed("packages/app/package.json"),
			checkout.placed("packages/app/data/notes.txt"),
			checkout.placed("packages/ui/package.json"),
			checkout.placed("node_modules/@octarr/app/package.json"),
			checkout.placed("node_modules/@octarr/app/data/notes.txt"),
			checkout.placed("packages/app/node_modules/app/README.md"),
			// The folder the checkout is in is named like a source directory. That makes source
			// of nothing in it: not of the workspace's own files, not of what is beside it
			checkout.placed_beside("other/notes.txt"),
			"/@fs/etc/passwd".to_owned(),
		],
	]
	.concat();

	assert_eq!(
		wrong(&checkout.dev(), false, &not_modules),
		Vec::<&str>::new()
	);
}

#[test]
fn the_database_is_kept_wherever_it_is_and_whatever_it_is_called() {
	let checkout = Checkout::new();

	// A database among the source files, under a name of its own, as a setting can have it
	for file in [
		"packages/app/src/store/state.sqlite",
		"packages/app/src/store/state.sqlite-wal",
		"packages/app/src/store/state.sqlite-shm",
		"packages/app/src/store/state.sqlite-journal",
		"packages/app/src/store/kept/monday.copy",
		"packages/app/src/store/kept/older/sunday.copy",
		"packages/app/src/store/seed.ts",
	] {
		checkout.write(file);
	}

	// By another name of the same file: a link, and a second name the disk gives it
	checkout.link("state.sqlite", "packages/app/src/store/linked.ts");
	checkout.link("store/kept", "packages/app/src/copies");
	crate::auth::testing::ok(std::fs::hard_link(
		checkout.app.join("src/store/state.sqlite-wal"),
		checkout.app.join("src/store/second.ts"),
	));

	let dev = checkout.dev_keeping("src/store/state.sqlite", "src/store/kept");
	let kept = [
		owned(&[
			"/src/store/state.sqlite",
			"/src/store/state.sqlite-wal",
			"/src/store/state.sqlite-shm",
			"/src/store/state.sqlite-journal",
			"/src/store/kept/monday.copy",
			"/src/store/kept/older/sunday.copy",
			"/@id/src/store/state.sqlite",
			"/@id/src/store/kept/monday.copy",
			"/node_modules/app/src/store/state.sqlite",
			"/node_modules/app/src/store/kept/monday.copy",
			"/src/store/linked.ts",
			"/src/store/second.ts",
			"/src/copies/monday.copy",
		]),
		vec![
			checkout.placed("packages/app/src/store/state.sqlite"),
			checkout.placed("packages/app/src/store/state.sqlite-shm"),
			checkout.placed("packages/app/src/store/kept/monday.copy"),
			checkout.placed("node_modules/@octarr/app/src/store/state.sqlite"),
		],
	]
	.concat();

	assert_eq!(wrong(&dev, false, &kept), Vec::<&str>::new());
	// A module beside them is a module still
	assert!(dev.opens("/src/store/seed.ts"));

	// A disk that takes a name in any case hands over the same file for it
	if checkout.app.join("SRC/STORE/STATE.SQLITE").exists() {
		assert!(!dev.opens("/src/STORE/STATE.SQLITE"));
		assert!(!dev.opens("/src/store/State.Sqlite-WAL"));
		assert!(!dev.opens("/src/store/KEPT/monday.copy"));
	}
}

#[test]
fn a_link_out_of_the_workspace_leads_to_no_module() {
	let checkout = Checkout::new();
	// Another checkout beside this one, with source files of its own
	let other = checkout.write_beside("other/packages/app/src/secret.ts");
	checkout.write_beside("other/node_modules/x/index.js");
	let other_root = other.ancestors().nth(4).map_or_default(Path::to_path_buf);

	// Links inside this workspace's source directories that lead into it
	crate::auth::testing::ok(std::os::unix::fs::symlink(
		&other_root,
		checkout.app.join("node_modules/other"),
	));
	crate::auth::testing::ok(std::os::unix::fs::symlink(
		&other,
		checkout.app.join("src/secret.ts"),
	));

	let dev = checkout.dev();
	let outside = [
		owned(&[
			"/node_modules/other/packages/app/src/secret.ts",
			"/node_modules/other/node_modules/x/index.js",
			"/@id/node_modules/other/packages/app/src/secret.ts",
			"/src/secret.ts",
			"/@id/src/secret.ts",
		]),
		vec![
			checkout.placed("packages/app/node_modules/other/packages/app/src/secret.ts"),
			checkout.placed("packages/app/src/secret.ts"),
			format!("/@fs{}", other.display()),
		],
	]
	.concat();

	assert_eq!(wrong(&dev, false, &outside), Vec::<&str>::new());
	// A link that stays inside the workspace leads to its source still
	assert!(dev.opens("/node_modules/@octarr/ui/src/components/field/field.astro"));
}

#[test]
fn a_backup_made_after_the_start_is_kept_under_any_other_name() {
	let checkout = Checkout::new();
	let dev = checkout.dev();
	let backups = checkout.app.join("data/backups");

	// The backup job's copies, written once the server runs, straight in and one folder down
	for (backup, module) in [
		("octarr-2026-02-01T00-00-00Z.db", "src/lib/later.ts"),
		("kept/monday.copy", "src/lib/monday.ts"),
	] {
		let path = backups.join(backup);
		crate::auth::testing::ok(std::fs::create_dir_all(path.parent().unwrap_or(&backups)));
		crate::auth::testing::ok(std::fs::write(&path, "SQLite format 3\0 of a backup"));
		// A second name for it among the modules, which says nothing of a database
		crate::auth::testing::ok(std::fs::hard_link(&path, checkout.app.join(module)));
	}

	let kept = owned(&[
		"/src/lib/later.ts",
		"/src/lib/monday.ts",
		"/@id/src/lib/later.ts",
		"/node_modules/app/src/lib/monday.ts",
	]);

	assert_eq!(wrong(&dev, false, &kept), Vec::<&str>::new());
	assert!(!dev.opens(&checkout.placed("packages/app/src/lib/later.ts")));
	// A module with two names, neither of them a backup, is a module still
	crate::auth::testing::ok(std::fs::hard_link(
		checkout.app.join("src/main.css"),
		checkout.app.join("src/copy.css"),
	));
	assert!(dev.opens("/src/main.css"));
	assert!(dev.opens("/src/copy.css"));
}

#[test]
fn a_backup_directory_too_big_to_read_keeps_every_file_with_two_names() {
	let checkout = Checkout::new();
	let backups = checkout.app.join("data/backups");

	for index in 0..=BACKUP_ENTRIES {
		crate::auth::testing::ok(std::fs::write(backups.join(format!("{index}.copy")), ""));
	}

	crate::auth::testing::ok(std::fs::hard_link(
		checkout.app.join("src/main.css"),
		checkout.app.join("src/copy.css"),
	));

	let dev = checkout.dev();

	// It can't tell, so it refuses; a file with one name needs no walk
	assert!(!dev.opens("/src/copy.css"));
	assert!(dev.opens("/src/lib/passkey-json.ts"));
}

#[test]
fn a_backup_directory_too_deep_to_read_keeps_every_file_with_two_names() {
	let checkout = Checkout::new();
	let deep = (0..=BACKUP_DEPTH).fold(checkout.app.join("data/backups"), |dir, level| {
		dir.join(level.to_string())
	});
	crate::auth::testing::ok(std::fs::create_dir_all(deep));
	crate::auth::testing::ok(std::fs::hard_link(
		checkout.app.join("src/main.css"),
		checkout.app.join("src/copy.css"),
	));

	let dev = checkout.dev();

	assert!(!dev.opens("/src/copy.css"));
	assert!(dev.opens("/src/lib/passkey-json.ts"));
}

#[test]
fn the_walk_of_the_backups_follows_no_link() {
	let checkout = Checkout::new();
	// A link in the backup directory to the source: what it leads to is no backup
	checkout.link("../../src", "packages/app/data/backups/source");
	crate::auth::testing::ok(std::fs::hard_link(
		checkout.app.join("src/main.css"),
		checkout.app.join("src/copy.css"),
	));

	let dev = checkout.dev();

	assert!(dev.opens("/src/copy.css"));
}

#[test]
fn a_backup_directory_that_cannot_be_seen_keeps_every_file() {
	use std::os::unix::fs::PermissionsExt as _;

	let checkout = Checkout::new();
	let data = checkout.app.join("data");
	crate::auth::testing::ok(std::fs::hard_link(
		checkout
			.app
			.join("data/backups/octarr-2026-01-01T00-00-00Z.db"),
		checkout.app.join("src/lib/later.ts"),
	));
	let dev = checkout.dev();

	// The folder the backups are in can't be searched: whether they are there can't be told
	crate::auth::testing::ok(std::fs::set_permissions(
		&data,
		std::fs::Permissions::from_mode(0o000),
	));
	// A user the permissions don't hold for (root, in a container) sees the folder all the same
	let denied = denies(&checkout.app.join("data/backups"));
	let answers = [dev.opens("/src/lib/later.ts"), dev.opens("/src/main.css")];
	crate::auth::testing::ok(std::fs::set_permissions(
		&data,
		std::fs::Permissions::from_mode(0o755),
	));

	// The backup's second name is refused whether the folder could be seen or not
	assert!(!answers[0]);
	// A module is refused only while the folder can't be seen
	assert_eq!(answers[1], !denied);
	// Seen again, a module is one
	assert!(dev.opens("/src/main.css"));
	assert!(!dev.opens("/src/lib/later.ts"));
}

#[test]
fn a_named_pipe_among_the_modules_is_refused_at_once() {
	let checkout = Checkout::new();
	let pipe = checkout.app.join("src/lib/pipe.ts");
	let made = std::process::Command::new("mkfifo").arg(&pipe).status();
	assert!(made.is_ok_and(|status| status.success()), "mkfifo");

	// Asked straight, as if the file had been swapped for a pipe since it was looked at: with
	// nothing to write to the pipe, an open that waits would never return
	let (answer, answered) = std::sync::mpsc::channel();
	std::thread::spawn(move || {
		let _ = answer.send(holds_sqlite(&pipe));
	});

	// A guard, not a clock: with the fix the answer is there at once
	assert_eq!(
		answered.recv_timeout(std::time::Duration::from_secs(5)),
		Ok(true)
	);
	assert!(!checkout.dev().opens("/src/lib/pipe.ts"));
}

#[test]
fn a_backup_directory_that_is_not_there_keeps_nothing() {
	let checkout = Checkout::new();
	let dev = checkout.dev_keeping("data/octarr.db", "data/nowhere/backups");

	assert!(dev.opens("/src/main.css"));
}

#[test]
fn a_sqlite_file_is_kept_whatever_it_is_called_and_with_one_name() {
	use std::os::unix::fs::PermissionsExt as _;

	let checkout = Checkout::new();
	let source = checkout.app.join("src/lib");
	let mut wal = vec![0x37, 0x7f, 0x06, 0x82];
	wal.extend_from_slice(&[0; 28]);

	// A database renamed, or copied, among the modules: no setting and no name gives it away
	crate::auth::testing::ok(std::fs::write(
		source.join("renamed.ts"),
		b"SQLite format 3\0\x10\0\x02\x02",
	));
	crate::auth::testing::ok(std::fs::write(source.join("log.ts"), &wal));
	wal[3] = 0x83;
	crate::auth::testing::ok(std::fs::write(source.join("other-log.ts"), &wal));
	// And one that can't be read, which could be anything
	crate::auth::testing::ok(std::fs::write(source.join("locked.ts"), "export {}\n"));
	crate::auth::testing::ok(std::fs::set_permissions(
		source.join("locked.ts"),
		std::fs::Permissions::from_mode(0o000),
	));

	let dev = checkout.dev();
	let kept = owned(&[
		"/src/lib/renamed.ts",
		"/src/lib/log.ts",
		"/src/lib/other-log.ts",
		"/@id/src/lib/renamed.ts",
	]);
	let refused = wrong(&dev, false, &kept);
	// A user the permissions don't hold for reads it, and finds a module
	let locked = denies(&source.join("locked.ts"));
	let locked_opens = dev.opens("/src/lib/locked.ts");

	crate::auth::testing::ok(std::fs::set_permissions(
		source.join("locked.ts"),
		std::fs::Permissions::from_mode(0o644),
	));

	assert_eq!(
		crate::auth::testing::ok(std::fs::metadata(source.join("renamed.ts"))).nlink(),
		1
	);
	assert_eq!(refused, Vec::<&str>::new());
	assert_eq!(locked_opens, !locked);

	// Text that only starts like one, a module shorter than the magic and an empty one are
	// modules still
	for (name, text) in [
		(
			"about.ts",
			&b"SQLite format 3 is what the engine writes"[..],
		),
		("short.ts", &b"SQL"[..]),
		("empty.ts", &b""[..]),
	] {
		crate::auth::testing::ok(std::fs::write(source.join(name), text));
		assert!(dev.opens(&format!("/src/lib/{name}")), "{name}");
	}
}

#[test]
fn only_a_workspaces_field_javascript_takes_for_true_makes_a_root() {
	let checkout = Checkout::new();
	let module = "/node_modules/@octarr/ui/src/components/field/field.astro";

	// The app's own manifest says something of workspaces: when it is false, the root is still
	// the workspace's, and the package the app depends on is inside it
	for falsy in ["false", "null", "0", "0.0", "-0", "\"\""] {
		crate::auth::testing::ok(std::fs::write(
			checkout.app.join("package.json"),
			format!("{{ \"name\": \"@octarr/app\", \"workspaces\": {falsy} }}\n"),
		));

		assert!(checkout.dev().opens(module), "{falsy}");
	}

	// When it is true, the app is a root of its own, and the other package is outside it
	for truthy in ["true", "1", "-1", "0.5", "\"x\"", "[]", "{}", "[\"a\"]"] {
		crate::auth::testing::ok(std::fs::write(
			checkout.app.join("package.json"),
			format!("{{ \"name\": \"@octarr/app\", \"workspaces\": {truthy} }}\n"),
		));

		assert!(!checkout.dev().opens(module), "{truthy}");
	}
}

#[test]
fn a_file_named_like_a_database_is_kept_though_no_setting_names_it() {
	let checkout = Checkout::new();

	for file in [
		"packages/app/src/old.db",
		"packages/app/src/old.db-wal",
		"packages/app/src/old.DB-SHM",
		"packages/app/src/.octarr-2026-01-01T00-00-00Z.db.0123456789abcdef.tmp",
		"packages/app/src/before-upgrade.db.bak",
		"packages/app/node_modules/.vite/deps/client.dbus.js",
	] {
		checkout.write(file);
	}

	let dev = checkout.dev();
	let kept = owned(&[
		"/src/old.db",
		"/src/old.db-wal",
		"/src/old.DB-SHM",
		"/src/.octarr-2026-01-01T00-00-00Z.db.0123456789abcdef.tmp",
		"/src/before-upgrade.db.bak",
		"/@id/src/old.db",
		"/node_modules/app/src/old.db",
	]);

	assert_eq!(wrong(&dev, false, &kept), Vec::<&str>::new());
	// Named like one only as far as a letter
	assert!(dev.opens("/node_modules/.vite/deps/client.dbus.js"));
}

#[test]
fn an_escape_names_the_file_the_server_would_read_or_none() {
	let checkout = Checkout::new();

	for file in [
		"packages/app/src/my file.ts",
		"packages/app/src/café.ts",
		"packages/app/src/a#b.ts",
		"packages/app/src/what?now.ts",
		"packages/app/src/a;b.ts",
	] {
		checkout.write(file);
	}

	let dev = checkout.dev();

	assert!(dev.opens("/src/my%20file.ts"));
	assert!(dev.opens("/src/caf%C3%A9.ts"));
	assert!(dev.opens("/@id/src/my%20file.ts"));
	assert!(dev.opens(&checkout.placed("packages/app/src/my%20file.ts")));
	// One of the server's handlers reads these escapes, another leaves them: two files
	assert!(!dev.opens("/src/a%23b.ts"));
	assert!(!dev.opens("/src/what%3Fnow.ts"));
	assert!(!dev.opens("/src/a%3Bb.ts"));
	// And a path the gate refuses names nothing here either
	assert!(!dev.opens("/src/%6dain.css"));
	assert!(!dev.opens("/src/../src/main.css"));
	assert!(!dev.opens("/src//main.css"));
	assert!(!dev.opens("/@id//etc/passwd"));
	assert!(!dev.opens("/src/caf%C3.ts"));
}

#[test]
fn a_server_whose_directory_is_not_there_hands_out_only_its_named_modules() {
	let dev = DevServer::new(
		"/srv/octarr/packages/app".into(),
		"/srv/octarr/packages/app/data/octarr.db".into(),
		"/srv/octarr/packages/app/data/backups".into(),
	);

	assert!(dev.opens("/@vite/client"));
	assert!(!dev.opens("/src/main.css"));
	assert!(!dev.opens("/@fs/srv/octarr/packages/app/src/main.css"));
}
