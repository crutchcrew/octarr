use std::sync::atomic::{AtomicU32, Ordering};

use octarr_core::db::{Database, DbOptions};
use octarr_core::service::{Head, Registrar, SummaryThreads};

use super::*;

/// A directory of its own, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
	fn new() -> Result<Self, std::io::Error> {
		static NEXT: AtomicU32 = AtomicU32::new(0);

		let dir = std::env::temp_dir().join(format!(
			"octarr-reload-{}-{}",
			std::process::id(),
			NEXT.fetch_add(1, Ordering::Relaxed)
		));
		std::fs::create_dir_all(dir.join("config"))?;
		Ok(Self(dir))
	}

	fn config(&self) -> PathBuf {
		self.0.join("config")
	}
}

impl Drop for Scratch {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

/// A reloader of `dir` with no services, and what it reports to.
async fn reloader(
	scratch: &Scratch,
) -> Result<(Arc<Reloader>, Arc<AppRegistry>, Registry), Box<dyn std::error::Error>> {
	let metrics = Registry::new();
	let db = Database::open(scratch.0.join("octarr.db"), DbOptions::default()).await?;
	db.migrate(&[]).await?;
	let (services, _) = Registrar::new().mount(&Head {
		db,
		registry: metrics.clone(),
		summaries: SummaryThreads::Caller,
	})?;
	let registry = Arc::new(AppRegistry::new(&metrics)?);
	let reloader = Arc::new(Reloader::new(
		Some(scratch.config()),
		services,
		Arc::clone(&registry),
		&metrics,
	)?);

	Ok((reloader, registry, metrics))
}

const SOLVER: &str =
	"[[apps]]\nkind = \"flaresolverr\"\nname = \"solver\"\nurl = \"http://solver.example:8191\"\n";

#[tokio::test]
async fn a_boot_turned_down_still_says_which_version_runs() -> Result<(), Box<dyn std::error::Error>>
{
	let scratch = Scratch::new()?;
	std::fs::write(
		scratch.config().join("broken.toml"),
		"[[apps]]\nkind = \"plex\"\n",
	)?;
	let (reloader, registry, metrics) = reloader(&scratch).await?;

	reloader.reload(Reason::Boot).await;

	assert!(registry.snapshot().rejected.is_some());
	let empty = AppsConfig::empty();
	let line = format!("octarr_config_info{{hash=\"{}\"}} 1\n", empty.hash());
	let text = metrics.render();
	assert!(text.contains(&line), "no {line:?} in:\n{text}");
	assert!(text.contains("octarr_config_reloads_total{outcome=\"rejected\"} 1\n"));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_change_made_after_the_boot_read_and_before_the_watch_is_read()
-> Result<(), Box<dyn std::error::Error>> {
	let scratch = Scratch::new()?;
	let (reloader, registry, _metrics) = reloader(&scratch).await?;

	reloader.reload(Reason::Boot).await;
	assert_eq!(registry.snapshot().config.apps.len(), 0);

	// Written while the rest of the boot runs, before the first poll is set up
	std::fs::write(scratch.config().join("solver.toml"), SOLVER)?;
	let watch = tokio::spawn(Arc::clone(&reloader).watch(None));

	let mut polls = 0;
	while registry.snapshot().config.apps.is_empty() && polls < 5 {
		tokio::time::sleep(POLL_EVERY).await;
		polls += 1;
	}
	watch.abort();

	assert_eq!(
		registry
			.snapshot()
			.config
			.apps
			.iter()
			.map(|app| app.name.as_str())
			.collect::<Vec<_>>(),
		["solver"]
	);
	Ok(())
}
