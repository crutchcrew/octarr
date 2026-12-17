use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU32, Ordering};

use octarr_core::config::Secret as ConfigSecret;
use octarr_core::config::files::CredentialSource;
use octarr_tentacles::sonarr::Sonarr;

use super::*;

fn sonarr(name: &str, url: &str, key: &str) -> App {
	App {
		kind: Kind::Sonarr,
		name: name.to_owned(),
		url: url.to_owned(),
		source: CredentialSource::Key {
			env: "SONARR_API_KEY".to_owned(),
		},
		credential: Credential::Key(ConfigSecret::new(key.to_owned())),
		file: Some("apps.toml".to_owned()),
	}
}

fn config(apps: &[App]) -> Result<AppsConfig, Box<dyn std::error::Error>> {
	static NEXT: AtomicU32 = AtomicU32::new(0);

	let dir = std::env::temp_dir().join(format!(
		"octarr-registry-{}-{}",
		std::process::id(),
		NEXT.fetch_add(1, Ordering::Relaxed)
	));
	let mut text = String::new();
	let mut env = Vec::new();

	for (index, app) in apps.iter().enumerate() {
		let Credential::Key(key) = &app.credential else {
			return Err("a key".into());
		};
		let variable = format!("KEY_{index}");

		let _ = writeln!(
			text,
			"[[apps]]\nkind = \"{}\"\nname = \"{}\"\nurl = \"{}\"\nkey_env = \"{variable}\"",
			app.kind, app.name, app.url
		);
		env.push((variable, key.expose().to_owned()));
	}

	std::fs::create_dir_all(&dir)?;
	std::fs::write(dir.join("apps.toml"), text)?;
	let loaded = AppsConfig::load(Some(&dir), &env.into_iter().collect(), &[]);
	let _ = std::fs::remove_dir_all(&dir);

	Ok(loaded?)
}

fn client_of(registry: &AppRegistry, name: &str) -> Option<Arc<Sonarr>> {
	registry.apps().get::<Sonarr>(name)
}

#[tokio::test]
async fn an_app_reached_as_before_keeps_its_client_and_a_changed_one_gets_a_new_one()
-> Result<(), Box<dyn std::error::Error>> {
	let metrics = Registry::new();
	let registry = AppRegistry::new(&metrics)?;

	let first = registry.apply(
		config(&[
			sonarr("one", "http://one.example", "key-1"),
			sonarr("two", "http://two.example", "key-2"),
		])?,
		|_| {},
	);
	let (one, two) = (client_of(&registry, "one"), client_of(&registry, "two"));
	let second = registry.apply(
		config(&[
			sonarr("one", "http://one.example", "key-1"),
			sonarr("two", "http://two.example", "another-key"),
			sonarr("three", "http://three.example", "key-3"),
		])?,
		|_| {},
	);

	assert_eq!(
		first,
		Ok(Changes {
			added: vec!["one".to_owned(), "two".to_owned()],
			..Changes::default()
		})
	);
	assert_eq!(
		second,
		Ok(Changes {
			added: vec!["three".to_owned()],
			changed: vec!["two".to_owned()],
			removed: Vec::new(),
		})
	);
	assert!(
		one.zip(client_of(&registry, "one"))
			.is_some_and(|(a, b)| Arc::ptr_eq(&a, &b))
	);
	assert!(
		two.zip(client_of(&registry, "two"))
			.is_some_and(|(a, b)| !Arc::ptr_eq(&a, &b))
	);
	Ok(())
}

#[tokio::test]
async fn a_removed_app_takes_its_series_with_it() -> Result<(), Box<dyn std::error::Error>> {
	let metrics = Registry::new();
	let registry = AppRegistry::new(&metrics)?;

	let _ = registry.apply(
		config(&[
			sonarr("one", "http://one.example", "key-1"),
			sonarr("two", "http://two.example", "key-2"),
		])?,
		|_| {},
	);
	let before = metrics.render();
	let changes = registry.apply(
		config(&[sonarr("one", "http://one.example", "key-1")])?,
		|_| {},
	);
	let after = metrics.render();

	assert!(
		before.contains("octarr_app_up{app=\"two\",kind=\"sonarr\"} 0\n"),
		"{before}"
	);
	assert_eq!(
		changes.map(|changes| changes.removed),
		Ok(vec!["two".to_owned()])
	);
	assert!(!after.contains("app=\"two\""), "{after}");
	assert!(
		after.contains("octarr_app_up{app=\"one\",kind=\"sonarr\"} 0\n"),
		"{after}"
	);
	assert_eq!(registry.apps().kinds(), BTreeSet::from([Kind::Sonarr]));
	Ok(())
}

#[tokio::test]
async fn the_services_get_the_new_clients_before_anything_can_read_the_new_registry()
-> Result<(), Box<dyn std::error::Error>> {
	let metrics = Registry::new();
	let registry = AppRegistry::new(&metrics)?;
	let _ = registry.apply(
		config(&[
			sonarr("one", "http://one.example", "key-1"),
			sonarr("two", "http://two.example", "key-2"),
		])?,
		|_| {},
	);
	let mut published = None;

	let changes = registry.apply(
		config(&[sonarr("one", "http://one.example", "key-1")])?,
		|apps| {
			published = Some((
				// Readers wait: the registry and the services change as one
				registry.state.try_read().is_err(),
				apps.get::<Sonarr>("two").is_none() && apps.get::<Sonarr>("one").is_some(),
				// The removed app's series are gone before a probe could get the lock back
				metrics.render().contains("app=\"two\""),
			));
		},
	);

	assert_eq!(published, Some((true, true, false)));
	assert_eq!(
		changes.map(|changes| changes.removed),
		Ok(vec!["two".to_owned()])
	);
	Ok(())
}

#[tokio::test]
async fn tells_the_pages_when_the_apps_change() -> Result<(), Box<dyn std::error::Error>> {
	let metrics = Registry::new();
	let events = Events::new(0);
	let registry = AppRegistry::new(&metrics)?.telling(events.clone());

	let applied = registry.apply(
		config(&[sonarr("one", "http://one.example", "key-1")])?,
		|_| {},
	);
	let after_apply = events.version();
	registry.reject(vec!["apps.toml: a problem".to_owned()]);
	let after_reject = events.version();
	registry.settle();
	let after_settle = events.version();
	registry.settle();

	assert!(applied.is_ok());
	assert_eq!(
		(after_apply, after_reject, after_settle, events.version()),
		(1, 2, 3, 3)
	);
	Ok(())
}

#[tokio::test]
async fn the_health_of_an_app_probed_on_demand_is_never_laid_over_a_reload()
-> Result<(), Box<dyn std::error::Error>> {
	let metrics = Registry::new();
	let registry = AppRegistry::new(&metrics)?.probed_on_demand([Kind::Sonarr]);
	let mock =
		octarr_mocks::sonarr::start(octarr_mocks::sonarr::SonarrState::example("key-1")).await?;
	let _ = registry.apply(
		config(&[
			sonarr("one", &mock.url(), "key-1"),
			sonarr("two", &mock.url(), "key-1"),
		])?,
		|_| {},
	);
	// Its service found the first app up
	let deadline = Instant::now() + std::time::Duration::from_secs(10);
	let found = client_of(&registry, "one")
		.ok_or("no client")?
		.probe(deadline)
		.await;

	// A health run read the apps, and before it set their gauges a reload gave the first a new
	// key and took the second away
	let stale = registry.snapshot();
	let _ = registry.apply(config(&[sonarr("one", &mock.url(), "key-2")])?, |_| {});
	registry.recall(&stale);
	let after = metrics.render();

	assert!(found.reachable);
	assert!(
		after.contains("octarr_app_up{app=\"one\",kind=\"sonarr\"} 0\n"),
		"{after}"
	);
	assert!(!after.contains("app=\"two\""), "{after}");
	Ok(())
}
