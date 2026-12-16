use std::time::Duration;

use octarr_core::apps::Kind;
use octarr_core::events::is_topic;
use octarr_tentacles::Instant;
use octarr_tentacles::http::{Connector, Secret};
use octarr_tentacles::transmission;

use super::*;

const SPAN: Duration = Duration::from_mins(1);

#[test]
fn a_budget_lets_six_requests_through_in_any_minute() {
	let mut budget = Budget::new(SPAN);
	let start = Instant::now();

	let first = budget.spend(start, 4);
	let second = budget.spend(start + Duration::from_secs(10), 2);
	let refused = budget.spend(start + Duration::from_secs(20), 1);
	let wait = budget.wait(start + Duration::from_secs(20), 1);
	// The first charge stays its whole minute, its last instant too, and leaves just after; the
	// second only after that
	let on_the_minute = budget.spend(start + SPAN, 4);
	let after = start + SPAN + LEFT;
	let at_minute = budget.spend(after, 4);
	let still_refused = budget.spend(after, 1);

	assert!(first && second);
	assert!(!refused);
	assert_eq!(wait, Duration::from_secs(40) + LEFT);
	assert!(!on_the_minute);
	assert!(at_minute);
	assert!(!still_refused);
	assert_eq!(budget.used(after), BUDGET);
}

#[test]
fn every_read_but_qbittorrent_s_capabilities_fits_in_the_budget() {
	for kind in [Kind::QBittorrent, Kind::Transmission, Kind::Sonarr] {
		for read in [
			Read::List,
			Read::Status,
			Read::Detail,
			Read::Capabilities,
			Read::Probe,
		] {
			let fits = charge(kind, read, true) <= BUDGET;

			assert_eq!(
				fits,
				!(kind == Kind::QBittorrent && read == Read::Capabilities),
				"{kind:?} {read:?}"
			);
		}
	}

	// What the tentacles send with their caches cold
	assert_eq!(cost(Kind::QBittorrent, Read::Detail), 4);
	assert_eq!(cost(Kind::QBittorrent, Read::Capabilities), 10);
	assert_eq!(cost(Kind::Transmission, Read::Status), 4);
	assert_eq!(cost(Kind::Transmission, Read::Probe), 2);
	// A Transmission's first reads each go twice, for its session
	assert_eq!(charge(Kind::Transmission, Read::List, true), 2);
	assert_eq!(charge(Kind::Transmission, Read::List, false), 1);
	assert_eq!(charge(Kind::QBittorrent, Read::List, true), 1);
}

#[test]
fn a_transfer_id_is_the_hash_its_client_takes() {
	let v1 = "0123456789abcdef0123456789ABCDEF01234567";
	let v2 = "0".repeat(64);

	assert!(is_transfer_id(Kind::QBittorrent, v1));
	assert!(is_transfer_id(Kind::QBittorrent, &v2));
	assert!(is_transfer_id(Kind::Transmission, v1));
	assert!(!is_transfer_id(Kind::Transmission, &v2));
	for bad in [
		"",
		"abc",
		"not-a-hash",
		&"g".repeat(40),
		&"0".repeat(41),
		"../etc",
	] {
		assert!(!is_transfer_id(Kind::QBittorrent, bad), "{bad}");
		assert!(!is_transfer_id(Kind::Transmission, bad), "{bad}");
	}
}

#[test]
fn clients_that_share_the_places_each_get_their_share_of_a_turn() {
	assert_eq!(window(0), POLL_DEADLINE);
	assert_eq!(window(FAN_OUT), POLL_DEADLINE);
	assert_eq!(window(FAN_OUT + 1), POLL_DEADLINE / 2);
	assert_eq!(window(FAN_OUT * 3), POLL_DEADLINE / 3);
}

#[test]
fn the_clients_are_read_from_the_configuration_under_the_lock()
-> Result<(), Box<dyn std::error::Error>> {
	let polls = octarr_core::metrics::Registry::new().counter("polls_test", "Polls", ["why"])?;
	let poller = Poller::new(SPAN, polls);
	let mut held = None;

	poller.sync_with(|| {
		held = Some(poller.slots.try_lock().is_err());
		Vec::new()
	});

	// A configuration read before a reload is never laid over one read after it: the second
	// read waits for the first to be laid down
	assert_eq!(held, Some(true));
	Ok(())
}

#[test]
fn a_transfer_s_topic_is_one_word_the_same_every_time_and_its_own() {
	let topic = transfer_topic("torrents", "0123456789abcdef0123456789abcdef01234567");

	assert!(is_topic(&topic), "{topic}");
	// The pages compute the same topic: the same bytes, the same hash
	assert_eq!(topic, "downloads.transfer.t3e40676ff3c4627e");
	assert_eq!(
		transfer_topic("my client", "a/b#c%d"),
		transfer_topic("my client", "a/b#c%d")
	);
	assert_ne!(transfer_topic("a", "bc"), transfer_topic("ab", "c"));
	assert!(is_topic(&transfer_topic("ünï", "%2F")));
}

#[tokio::test(start_paused = true)]
async fn a_client_reloaded_with_a_new_password_keeps_what_it_was_sent()
-> Result<(), Box<dyn std::error::Error>> {
	let polls = octarr_core::metrics::Registry::new().counter("polls_test", "Polls", ["why"])?;
	let poller = Poller::new(TICK, polls);
	let connector = Connector::new()?;
	let daemon = |password: &str| -> Result<Client, Box<dyn std::error::Error>> {
		let settings = Transmission::settings(
			"http://127.0.0.1:9091",
			Some(("example-user", Secret::new(password))),
		)?;

		Ok(Client {
			name: Arc::from("daemon"),
			kind: Kind::Transmission,
			client: Arc::new(Transmission::new(
				&connector,
				"daemon",
				settings,
				transmission::Options::default(),
			)),
		})
	};
	let before = poller.sync_with(|| daemon("first-password").into_iter().collect());
	let first = before.first().ok_or("no slot")?;
	let filled = (0..BUDGET).all(|_| first.admit().is_ok());

	// The same client at the same address, with a new password: a new tentacle and a new slot
	let after = poller.sync_with(|| daemon("second-password").into_iter().collect());
	let second = after.first().ok_or("no slot")?;
	let replaced = !Arc::ptr_eq(first, second);
	let at_once = second.admit().is_ok();
	tokio::time::advance((TICK * SPAN_TICKS).saturating_sub(Duration::from_secs(1))).await;
	let within_the_minute = second.admit().is_ok();
	tokio::time::advance(Duration::from_secs(1) + LEFT).await;
	let past_the_minute = second.admit().is_ok();

	assert!(filled && replaced);
	assert!(!at_once && !within_the_minute);
	assert!(past_the_minute);
	Ok(())
}

#[tokio::test]
async fn a_watched_ask_sends_nothing_once_the_last_page_closes_before_its_task_wakes()
-> Result<(), Box<dyn std::error::Error>> {
	let mock = octarr_mocks::transmission::start(
		octarr_mocks::transmission::TransmissionState::example("example-user", "example-password"),
	)
	.await?;
	let polls = octarr_core::metrics::Registry::new().counter("polls_test", "Polls", ["why"])?;
	let poller = Poller::new(TICK, polls);
	let connector = Connector::new()?;
	let settings = Transmission::settings(
		&mock.url(),
		Some(("example-user", Secret::new("example-password"))),
	)?;
	let tentacle = Arc::new(Transmission::new(
		&connector,
		"daemon",
		settings,
		transmission::Options::default(),
	));
	let slots = poller.sync_with(|| {
		vec![Client {
			name: Arc::from("daemon"),
			kind: Kind::Transmission,
			client: Arc::clone(&tentacle) as Arc<dyn DownloadClient>,
		}]
	});
	let slot = slots.first().ok_or("no slot")?;
	let events = octarr_core::events::Events::new(0);
	events.watches().admit(|owner| owner == "downloads");
	let page = events.watches().hold(&["downloads".to_owned()]);
	let turn = Turn::new(slot, Some(events.watches().watching("downloads")));
	// The ask's task holds its turn open and has not woken since
	let _closing = Closing(Arc::clone(&turn));

	let while_watched = turn.admit().is_ok();
	drop(page);
	let after_close = turn.admit();
	let deadline = Instant::now() + Duration::from_secs(10);
	let status = gated(
		Arc::clone(&turn) as Arc<dyn Gate>,
		tentacle.status(deadline),
	)
	.await;

	assert!(while_watched);
	assert!(after_close.is_err());
	assert!(!status.reachable);
	assert_eq!(mock.requests().len(), 0);
	// Only the send let through while the page watched is charged
	assert_eq!(poller.spent("daemon"), 1);
	Ok(())
}
