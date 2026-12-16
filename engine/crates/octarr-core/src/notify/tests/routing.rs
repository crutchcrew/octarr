use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

use super::*;
use crate::notify::digest::Pending;

#[test]
fn sends_what_needs_the_owner_now_and_the_rest_in_the_digest() -> TestResult {
	let now = [
		Category::Decision,
		Category::Escalation,
		Category::Outage,
		Category::SafeMode,
	];
	let later = [
		Category::Fixed,
		Category::Waiting,
		Category::UnknownMessage,
		Category::Stopgap,
		Category::Summary,
		Category::Info,
	];

	let routes_now = now.map(Category::route);
	let routes_later = later.map(Category::route);
	let step_up = event("i", Category::Fixed, Signal::Escalated { level: 1 })?.route();
	let reminder = event("i", Category::Waiting, Signal::Reminder(Reminder::Day))?.route();
	let resolved = event("i", Category::Outage, Signal::Resolved)?.route();

	assert!(routes_now.iter().all(|route| *route == Route::Immediate));
	assert!(routes_later.iter().all(|route| *route == Route::Digest));
	assert_eq!(step_up, Route::Immediate);
	assert_eq!(reminder, Route::Immediate);
	assert_eq!(resolved, Route::Digest);
	Ok(())
}

#[tokio::test]
async fn tells_of_an_incident_once_however_many_passes_see_it() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let outage = event("outage-vpn", Category::Outage, Signal::Opened)?;

	let mut outcomes = Vec::new();

	for pass in 0..10 {
		outcomes.push(notifier.notify(&outage, NOW + pass * 300).await);
	}

	assert_eq!(outcomes[0], Outcome::Sent);
	assert!(
		outcomes[1..]
			.iter()
			.all(|outcome| *outcome == Outcome::Deduplicated)
	);
	assert_eq!(notifier.transport().sent().len(), 1);
	Ok(())
}

#[tokio::test]
async fn takes_a_flap_within_the_cooldown_for_the_same_incident() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let opened = event("flappy", Category::Outage, Signal::Opened)?;
	let resolved = event("flappy", Category::Outage, Signal::Resolved)?;

	let first = notifier.notify(&opened, NOW).await;
	let mut flaps = Vec::new();

	for cycle in 1..=5 {
		flaps.push(notifier.notify(&resolved, NOW + cycle * 600).await);
		flaps.push(notifier.notify(&opened, NOW + cycle * 600 + 60).await);
	}

	let ended = notifier.notify(&resolved, NOW + HOUR).await;
	let again = notifier.notify(&opened, NOW + HOUR + 6 * HOUR).await;

	assert_eq!(first, Outcome::Sent);
	// The first end is a digest line, every later step a repeat
	assert_eq!(flaps[0], Outcome::QueuedForDigest);
	assert!(
		flaps[1..]
			.iter()
			.all(|outcome| *outcome == Outcome::Deduplicated)
	);
	assert_eq!(ended, Outcome::Deduplicated);
	assert_eq!(again, Outcome::Sent);
	assert_eq!(notifier.transport().sent().len(), 2);
	Ok(())
}

#[tokio::test]
async fn tells_each_step_up_once_and_never_a_step_down() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let opened = event("stuck", Category::Escalation, Signal::Opened)?;
	let level = |level| event("stuck", Category::Escalation, Signal::Escalated { level });

	let outcomes = [
		notifier.notify(&opened, NOW).await,
		notifier.notify(&level(1)?, NOW + 60).await,
		notifier.notify(&level(1)?, NOW + 120).await,
		notifier.notify(&level(2)?, NOW + 180).await,
		notifier.notify(&level(1)?, NOW + 240).await,
	];
	let sent = notifier.transport().sent();

	assert_eq!(
		outcomes,
		[
			Outcome::Sent,
			Outcome::Sent,
			Outcome::Deduplicated,
			Outcome::Sent,
			Outcome::Deduplicated,
		]
	);
	assert!(sent[2].title().starts_with("Escalated (level 2): "));
	assert_eq!(sent[2].priority(), Priority::Max);
	// Every message about the incident replaces the one before it on the phone
	assert!(
		sent.iter()
			.all(|message| message.sequence_id() == sent[0].sequence_id())
	);
	Ok(())
}

#[tokio::test]
async fn reminds_of_an_open_decision_after_a_day_and_after_three_once_each() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let decision = decision("d-r", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?;
	let opened = asking("waiting", decision.clone())?;
	let mut day = asking("waiting", decision.clone())?;
	day.signal = Signal::Reminder(Reminder::Day);
	let mut three_days = asking("waiting", decision)?;
	three_days.signal = Signal::Reminder(Reminder::ThreeDays);

	let outcomes = [
		notifier.notify(&opened, NOW).await,
		notifier.notify(&opened, NOW + 12 * HOUR).await,
		notifier
			.notify(&day, NOW + Reminder::Day.after_seconds())
			.await,
		notifier.notify(&day, NOW + 30 * HOUR).await,
		notifier
			.notify(&three_days, NOW + Reminder::ThreeDays.after_seconds())
			.await,
		notifier.notify(&three_days, NOW + 80 * HOUR).await,
	];
	let titles: Vec<String> = notifier
		.transport()
		.sent()
		.iter()
		.map(|message| message.title().to_owned())
		.collect();

	assert_eq!(
		outcomes,
		[
			Outcome::Sent,
			Outcome::Deduplicated,
			Outcome::Sent,
			Outcome::Deduplicated,
			Outcome::Sent,
			Outcome::Deduplicated,
		]
	);
	assert_eq!(
		titles,
		[
			"Something about waiting",
			"Still open after a day: Something about waiting",
			"Still open after three days: Something about waiting",
		]
	);
	Ok(())
}

#[tokio::test]
async fn keeps_one_digest_line_per_incident_with_its_latest_word() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let fixed = event("fixed-1", Category::Fixed, Signal::Opened)?;
	let unknown = event("unknown-1", Category::UnknownMessage, Signal::Opened)?;

	let outcomes = [
		notifier.notify(&fixed, NOW).await,
		notifier.notify(&fixed, NOW + 60).await,
		notifier.notify(&unknown, NOW + 120).await,
		notifier
			.notify(
				&event("fixed-1", Category::Fixed, Signal::Resolved)?,
				NOW + 180,
			)
			.await,
	];

	assert_eq!(
		outcomes,
		[
			Outcome::QueuedForDigest,
			Outcome::Deduplicated,
			Outcome::QueuedForDigest,
			Outcome::Deduplicated,
		]
	);
	assert_eq!(notifier.digest_lines(), 2);
	assert_eq!(notifier.transport().sent().len(), 0);
	Ok(())
}

#[tokio::test]
async fn sends_the_digest_at_its_hour_and_not_before() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let unknown = event("unknown-2", Category::UnknownMessage, Signal::Opened)?;

	notifier.notify(&unknown, NOW).await;
	let due = notifier.digest_due();
	let early = notifier.flush_digest(NOW + 30 * 60).await;
	let on_time = notifier.flush_digest(NOW + HOUR).await;
	let after = notifier.flush_digest(NOW + 2 * HOUR).await;
	let sent = notifier.transport().sent();

	assert_eq!(due, Some(NOW + HOUR));
	assert_eq!(early, None);
	assert_eq!(on_time, Some(Outcome::Sent));
	assert_eq!(after, None);
	assert_eq!(sent.len(), 1);
	assert_eq!(sent[0].title(), "Daily digest: 1 update");
	assert_eq!(
		sent[0].body(),
		"Unknown messages seen\n• Something about unknown-2"
	);
	assert_eq!(sent[0].priority(), Priority::Low);
	assert_eq!(sent[0].buttons().len(), 0);
	Ok(())
}

#[test]
fn schedules_the_digest_at_the_local_hour_within_one_window() -> TestResult {
	let utc = DigestSchedule::new(9, 0, Duration::from_hours(24))?;
	// 09:00 at UTC+2 is 07:00 UTC
	let east = DigestSchedule::new(9, 120, Duration::from_hours(24))?;
	let twice_a_day = DigestSchedule::new(9, 0, Duration::from_hours(12))?;

	let after_eight = utc.next_after(NOW);
	let after_nine = utc.next_after(NOW + HOUR);
	let east_after_eight = east.next_after(NOW);
	let twice = twice_a_day.next_after(NOW + 2 * HOUR);

	assert_eq!(after_eight, NOW + HOUR);
	assert_eq!(after_nine, NOW + 25 * HOUR);
	assert_eq!(east_after_eight, NOW + 23 * HOUR);
	assert_eq!(twice, NOW + 13 * HOUR);
	assert!(DigestSchedule::new(24, 0, Duration::from_hours(24)).is_err());
	assert!(DigestSchedule::new(9, 15 * 60, Duration::from_hours(24)).is_err());
	assert!(DigestSchedule::new(9, 0, Duration::from_mins(90)).is_err());
	assert!(DigestSchedule::new(9, 0, Duration::from_hours(24 * 8)).is_err());
	Ok(())
}

#[test]
fn queues_a_line_for_at_most_a_window() -> TestResult {
	let schedule = DigestSchedule::new(6, -300, Duration::from_hours(24))?;

	let waits: Vec<i64> = (0..48)
		.map(|step| NOW + step * 1_800 + 7)
		.map(|at| schedule.next_after(at) - at)
		.collect();

	assert!(waits.iter().all(|wait| (1..=24 * HOUR).contains(wait)));
	Ok(())
}

#[tokio::test]
async fn holds_back_what_passes_the_flood_cap_and_sends_it_when_the_hour_has_room() -> TestResult {
	let mut settings = settings()?;
	settings.flood_cap = 3;
	let notifier = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;

	let mut outcomes = Vec::new();

	for at in 0..10 {
		let outage = event(&format!("app-{at}"), Category::Outage, Signal::Opened)?;
		outcomes.push(notifier.notify(&outage, NOW + at).await);
	}

	let held_lines = notifier.digest_lines();
	let later = notifier
		.notify(
			&event("app-5", Category::Outage, Signal::Opened)?,
			NOW + HOUR,
		)
		.await;

	assert_eq!(&outcomes[..3], [Outcome::Sent; 3]);
	assert_eq!(&outcomes[3..], [Outcome::RateLimited; 7]);
	assert_eq!(held_lines, 7);
	assert_eq!(later, Outcome::Sent);
	// The line it left in the digest went with it
	assert_eq!(notifier.digest_lines(), 6);
	assert_eq!(notifier.transport().sent().len(), 4);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn tries_again_with_a_growing_wait_while_the_failure_may_pass() -> TestResult {
	let transport = Recorder::failing(&[TransportError::Retryable, TransportError::Retryable]);
	let notifier = notifier(transport)?;
	let outage = event("retry", Category::Outage, Signal::Opened)?;
	let started = tokio::time::Instant::now();

	let outcome = notifier.notify(&outage, NOW).await;
	let waited = started.elapsed();

	assert_eq!(outcome, Outcome::Sent);
	assert_eq!(notifier.transport().calls(), 3);
	// Two seconds, then four
	assert_eq!(waited, Duration::from_secs(6));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn gives_up_after_the_last_try_and_sends_on_a_later_pass() -> TestResult {
	let transport = Recorder::failing(&[TransportError::Retryable; 4]);
	let notifier = notifier(transport)?;
	let outage = event("down", Category::Outage, Signal::Opened)?;

	let first = notifier.notify(&outage, NOW).await;
	let next_pass = notifier.notify(&outage, NOW + 300).await;

	assert_eq!(first, Outcome::Failed);
	assert_eq!(next_pass, Outcome::Sent);
	assert_eq!(notifier.transport().calls(), 5);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn stops_at_a_refusal_without_trying_again() -> TestResult {
	let transport = Recorder::failing(&[TransportError::Permanent]);
	let notifier = notifier(transport)?;
	let outage = event("refused", Category::Outage, Signal::Opened)?;

	let outcome = notifier.notify(&outage, NOW).await;

	assert_eq!(outcome, Outcome::Failed);
	assert_eq!(notifier.transport().calls(), 1);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn keeps_the_digest_when_it_fails_and_sends_it_on_the_next_call() -> TestResult {
	let transport = Recorder::failing(&[TransportError::Permanent]);
	let notifier = notifier(transport)?;

	notifier
		.notify(&event("a", Category::Fixed, Signal::Opened)?, NOW)
		.await;
	let failed = notifier.flush_digest(NOW + HOUR).await;
	notifier
		.notify(
			&event("b", Category::Stopgap, Signal::Opened)?,
			NOW + HOUR + 1,
		)
		.await;
	let retried = notifier.flush_digest(NOW + HOUR + 60).await;
	let sent = notifier.transport().sent();

	assert_eq!(failed, Some(Outcome::Failed));
	assert_eq!(retried, Some(Outcome::Sent));
	assert_eq!(sent.len(), 1);
	assert_eq!(sent[0].title(), "Daily digest: 2 updates");
	Ok(())
}

#[tokio::test]
async fn forgets_the_oldest_ended_incidents_past_its_bound() -> TestResult {
	let mut settings = settings()?;
	settings.incidents_max = 50;
	settings.flood_cap = u32::MAX;
	let notifier = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;

	for at in 0..200 {
		let key = format!("i-{at}");
		notifier
			.notify(&event(&key, Category::Fixed, Signal::Opened)?, NOW + at)
			.await;
		notifier
			.notify(&event(&key, Category::Fixed, Signal::Resolved)?, NOW + at)
			.await;
	}

	assert!(notifier.remembered() <= 50);
	Ok(())
}

#[tokio::test]
async fn caps_every_text_and_keeps_the_link_under_the_base() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let mut long = event("long", Category::Outage, Signal::Opened)?;
	long.title = "T".repeat(500);
	long.body = "é".repeat(2_000);
	long.page = Some("//evil.example/".to_owned());

	notifier.notify(&long, NOW).await;
	let sent = notifier.transport().sent();

	assert!(sent[0].title().len() <= TITLE_MAX);
	assert!(sent[0].title().ends_with('…'));
	assert!(sent[0].body().len() <= BODY_MAX);
	assert_eq!(sent[0].click(), "https://octarr.example/");
	assert!(sent[0].sequence_id().len() <= 64);
	assert!(!sent[0].sequence_id().contains("long"));
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn puts_back_a_message_whose_send_was_dropped_mid_flight() -> TestResult {
	let mut settings = settings()?;
	settings.flood_cap = 1;
	let notifier = Notifier::new(Recorder::hanging(1), settings, key()?, Redactor::default())?;
	let outage = event("dropped", Category::Outage, Signal::Opened)?;

	let cancelled =
		tokio::time::timeout(Duration::from_secs(5), notifier.notify(&outage, NOW)).await;
	let remembered = notifier.remembered();
	let next_pass = notifier.notify(&outage, NOW + 60).await;

	assert!(cancelled.is_err());
	assert_eq!(remembered, 0);
	// Neither suppressed as heard nor counted against the hour
	assert_eq!(next_pass, Outcome::Sent);
	assert_eq!(notifier.transport().sent().len(), 1);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn puts_back_a_digest_whose_send_was_dropped_mid_flight() -> TestResult {
	let notifier = notifier(Recorder::hanging(1))?;
	notifier
		.notify(&event("a", Category::Fixed, Signal::Opened)?, NOW)
		.await;

	let cancelled =
		tokio::time::timeout(Duration::from_secs(5), notifier.flush_digest(NOW + HOUR)).await;
	let waiting = notifier.digest_lines();
	let retried = notifier.flush_digest(NOW + HOUR + 60).await;

	assert!(cancelled.is_err());
	assert_eq!(waiting, 1);
	assert_eq!(retried, Some(Outcome::Sent));
	assert_eq!(notifier.digest_lines(), 0);
	Ok(())
}

/// A transport whose first send waits to be released and then fails, and whose later sends
/// go through.
#[derive(Debug, Default)]
struct Gate {
	release: Notify,
	calls: std::sync::Mutex<usize>,
}

impl NotifyTransport for Gate {
	fn send<'a>(&'a self, _: &'a Notification) -> BoxFuture<'a, Result<(), TransportError>> {
		Box::pin(async move {
			let first = {
				let mut calls = self
					.calls
					.lock()
					.unwrap_or_else(std::sync::PoisonError::into_inner);
				*calls += 1;
				*calls == 1
			};

			if first {
				self.release.notified().await;
				return Err(TransportError::Permanent);
			}

			Ok(())
		})
	}
}

#[tokio::test]
async fn never_lets_an_older_failure_undo_a_newer_message() -> TestResult {
	let notifier = Arc::new(notifier(Gate::default())?);
	let level = |level| event("race", Category::Escalation, Signal::Escalated { level });
	let older = level(1)?;
	let newer = level(2)?;

	let (first, second) = tokio::join!(notifier.notify(&older, NOW), async {
		tokio::task::yield_now().await;
		let outcome = notifier.notify(&newer, NOW + 1).await;
		notifier.transport().release.notify_one();
		outcome
	});
	let again = [
		notifier.notify(&newer, NOW + 2).await,
		notifier.notify(&older, NOW + 3).await,
	];

	assert_eq!(first, Outcome::Failed);
	assert_eq!(second, Outcome::Sent);
	assert_eq!(again, [Outcome::Deduplicated; 2]);
	Ok(())
}

#[tokio::test]
async fn keeps_exactly_its_bound_of_incidents_in_a_burst() -> TestResult {
	let mut settings = settings()?;
	settings.incidents_max = 5;
	let notifier = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;

	for at in 0..50 {
		let key = format!("burst-{at}");
		// All in the same second
		notifier
			.notify(&event(&key, Category::Fixed, Signal::Opened)?, NOW)
			.await;
		notifier
			.notify(&event(&key, Category::Fixed, Signal::Resolved)?, NOW)
			.await;
	}

	assert_eq!(notifier.remembered(), 5);
	Ok(())
}

#[tokio::test]
async fn stores_a_digest_line_already_scrubbed_and_cut() -> TestResult {
	let notifier = Notifier::new(
		Recorder::default(),
		settings()?,
		key()?,
		Redactor::new(["hunter2"]),
	)?;
	let mut long = event("long", Category::Fixed, Signal::Opened)?;
	long.title = format!("hunter2 {}", "x".repeat(10_000));

	notifier.notify(&long, NOW).await;
	let stored: Vec<String> = notifier
		.lock()
		.pending
		.lines
		.iter()
		.map(|line| line.text.clone())
		.collect();

	assert_eq!(stored.len(), 1);
	assert!(stored[0].len() <= TITLE_MAX);
	assert!(stored[0].starts_with(MASK));
	Ok(())
}

#[test]
fn holds_the_bound_on_lines_when_a_failed_digest_comes_back() -> TestResult {
	let schedule = DigestSchedule::default();
	let mut pending = Pending::default();

	for at in 0..LINES_MAX {
		let key = incident(&format!("old-{at}"))?;
		pending.queue(
			&key,
			Category::Fixed,
			"old".to_owned(),
			false,
			NOW,
			&schedule,
		);
	}

	let taken = pending.take(NOW + HOUR);

	for at in 0..10 {
		let key = incident(&format!("new-{at}"))?;
		pending.queue(
			&key,
			Category::Fixed,
			"new".to_owned(),
			false,
			NOW,
			&schedule,
		);
	}

	pending.restore(taken);

	assert_eq!(pending.lines.len(), LINES_MAX);
	assert_eq!(pending.dropped, 10);
	Ok(())
}

#[tokio::test]
async fn sends_no_second_digest_for_a_slot_when_the_clock_is_set_back() -> TestResult {
	let notifier = notifier(Recorder::default())?;

	notifier
		.notify(&event("a", Category::Fixed, Signal::Opened)?, NOW)
		.await;
	let first = notifier.flush_digest(NOW + HOUR).await;
	// The clock goes back two hours
	notifier
		.notify(&event("b", Category::Fixed, Signal::Opened)?, NOW - HOUR)
		.await;
	let due = notifier.digest_due();
	let same_slot = notifier.flush_digest(NOW + HOUR).await;

	assert_eq!(first, Some(Outcome::Sent));
	assert_eq!(due, Some(NOW + 25 * HOUR));
	assert_eq!(same_slot, None);
	assert_eq!(notifier.transport().sent().len(), 1);
	Ok(())
}

#[tokio::test]
async fn sends_an_unknown_message_within_a_day_whatever_the_window() -> TestResult {
	let mut settings = settings()?;
	settings.digest = DigestSchedule::new(9, 0, Duration::from_hours(7 * 24))?;
	let fixed_only = Notifier::new(
		Recorder::default(),
		settings.clone(),
		key()?,
		Redactor::default(),
	)?;
	let with_unknown = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;

	fixed_only
		.notify(&event("a", Category::Fixed, Signal::Opened)?, NOW)
		.await;
	with_unknown
		.notify(&event("a", Category::Fixed, Signal::Opened)?, NOW)
		.await;
	with_unknown
		.notify(
			&event("u", Category::UnknownMessage, Signal::Opened)?,
			NOW + 60,
		)
		.await;

	let weekly = fixed_only.digest_due().ok_or("a digest is due")?;
	let daily = with_unknown.digest_due().ok_or("a digest is due")?;

	assert!(weekly > NOW + 24 * HOUR);
	assert!(daily <= NOW + 60 + 24 * HOUR);
	Ok(())
}

/// A zone one hour east of UTC that moves to two hours east at `switch`.
struct Summer {
	switch: i64,
}

impl LocalOffset for Summer {
	fn offset_minutes(&self, utc: i64) -> i32 {
		if utc < self.switch { 60 } else { 120 }
	}
}

#[test]
fn keeps_the_local_hour_across_a_daylight_saving_change() -> TestResult {
	let zone = Arc::new(Summer {
		switch: NOW + 12 * HOUR,
	});
	let schedule = DigestSchedule::in_zone(9, zone, Duration::from_hours(24))?;

	let before = schedule.next_after(NOW - 2 * HOUR);
	let after = schedule.next_after(NOW + 13 * HOUR);

	// 09:00 at UTC+1 is 08:00 UTC; the next day at UTC+2 it is 07:00 UTC
	assert_eq!(before, NOW);
	assert_eq!(after, NOW + 23 * HOUR);
	Ok(())
}

#[tokio::test]
async fn tells_of_a_waiting_incident_that_comes_to_need_an_answer() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let waiting = event("season-3", Category::Waiting, Signal::Opened)?;
	let first = decision("d-1", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?;
	let second = decision("d-2", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?;
	let reminder = |decision: &Decision, reminder| -> Result<Event, NotifyError> {
		let mut event = asking("season-3", decision.clone())?;
		event.signal = Signal::Reminder(reminder);
		Ok(event)
	};

	let outcomes = [
		notifier.notify(&waiting, NOW).await,
		notifier.notify(&waiting, NOW + 60).await,
		notifier
			.notify(&asking("season-3", first.clone())?, NOW + 120)
			.await,
		notifier
			.notify(&asking("season-3", first.clone())?, NOW + 180)
			.await,
		notifier
			.notify(&reminder(&first, Reminder::Day)?, NOW + 24 * HOUR)
			.await,
		notifier
			.notify(&asking("season-3", second.clone())?, NOW + 25 * HOUR)
			.await,
		notifier
			.notify(&reminder(&second, Reminder::Day)?, NOW + 49 * HOUR)
			.await,
		notifier
			.notify(&reminder(&first, Reminder::Day)?, NOW + 50 * HOUR)
			.await,
	];

	assert_eq!(
		outcomes,
		[
			Outcome::QueuedForDigest,
			Outcome::Deduplicated,
			Outcome::Sent,
			Outcome::Deduplicated,
			Outcome::Sent,
			Outcome::Sent,
			Outcome::Sent,
			Outcome::Deduplicated,
		]
	);
	Ok(())
}

#[tokio::test]
async fn tells_of_a_digest_only_incident_that_turns_into_an_outage() -> TestResult {
	let notifier = notifier(Recorder::default())?;

	let outcomes = [
		notifier
			.notify(&event("vpn", Category::Waiting, Signal::Opened)?, NOW)
			.await,
		notifier
			.notify(&event("vpn", Category::Outage, Signal::Opened)?, NOW + 60)
			.await,
		notifier
			.notify(&event("vpn", Category::Outage, Signal::Opened)?, NOW + 120)
			.await,
	];

	assert_eq!(
		outcomes,
		[
			Outcome::QueuedForDigest,
			Outcome::Sent,
			Outcome::Deduplicated,
		]
	);
	Ok(())
}

#[tokio::test]
async fn refuses_settings_out_of_bounds() -> TestResult {
	let mut zero_cap = settings()?;
	zero_cap.flood_cap = 0;
	let mut slow = settings()?;
	slow.backoff = Duration::from_secs(120);
	let mut long_cooldown = settings()?;
	long_cooldown.cooldown = Duration::from_hours(24 * 40);

	for settings in [zero_cap, slow, long_cooldown] {
		let built = Notifier::new(Recorder::default(), settings, key()?, Redactor::default());

		assert!(built.is_err());
	}

	Ok(())
}

/// A transport whose first two sends wait each for its own release and then fail, and whose
/// later sends go through.
#[derive(Debug, Default)]
struct Gates {
	first: Notify,
	second: Notify,
	calls: std::sync::Mutex<usize>,
}

impl NotifyTransport for Gates {
	fn send<'a>(&'a self, _: &'a Notification) -> BoxFuture<'a, Result<(), TransportError>> {
		Box::pin(async move {
			let call = {
				let mut calls = self
					.calls
					.lock()
					.unwrap_or_else(std::sync::PoisonError::into_inner);
				*calls += 1;
				*calls
			};

			match call {
				1 => self.first.notified().await,
				2 => self.second.notified().await,
				_ => return Ok(()),
			}

			Err(TransportError::Permanent)
		})
	}
}

/// Sends an older and a newer step up of one incident at once, fails both in the order asked,
/// and returns the notifier with both outcomes.
async fn both_fail(
	newer_first: bool,
) -> Result<(Notifier<Gates>, [Outcome; 2]), Box<dyn std::error::Error>> {
	let notifier = notifier(Gates::default())?;
	let older = event("both", Category::Escalation, Signal::Escalated { level: 1 })?;
	let newer = event("both", Category::Escalation, Signal::Escalated { level: 2 })?;

	let (first, second, ()) = tokio::join!(
		notifier.notify(&older, NOW),
		async {
			tokio::task::yield_now().await;
			notifier.notify(&newer, NOW + 1).await
		},
		async {
			while notifier.in_flight() < 2 {
				tokio::task::yield_now().await;
			}

			let gates = notifier.transport();
			let (sooner, later) = if newer_first {
				(&gates.second, &gates.first)
			} else {
				(&gates.first, &gates.second)
			};

			sooner.notify_one();

			while notifier.in_flight() > 1 {
				tokio::task::yield_now().await;
			}

			later.notify_one();
		}
	);

	Ok((notifier, [first, second]))
}

#[tokio::test]
async fn leaves_nothing_told_when_two_sends_fail_older_first() -> TestResult {
	let (notifier, outcomes) = both_fail(false).await?;

	let remembered = notifier.remembered();
	let retries = [
		notifier
			.notify(
				&event("both", Category::Escalation, Signal::Escalated { level: 1 })?,
				NOW + 60,
			)
			.await,
		notifier
			.notify(
				&event("both", Category::Escalation, Signal::Escalated { level: 2 })?,
				NOW + 61,
			)
			.await,
	];

	assert_eq!(outcomes, [Outcome::Failed; 2]);
	assert_eq!(remembered, 0);
	assert_eq!(notifier.in_flight(), 0);
	assert_eq!(retries, [Outcome::Sent; 2]);
	Ok(())
}

#[tokio::test]
async fn leaves_nothing_told_when_two_sends_fail_newer_first() -> TestResult {
	let (notifier, outcomes) = both_fail(true).await?;

	let remembered = notifier.remembered();
	let retries = [
		notifier
			.notify(
				&event("both", Category::Escalation, Signal::Escalated { level: 1 })?,
				NOW + 60,
			)
			.await,
		notifier
			.notify(
				&event("both", Category::Escalation, Signal::Escalated { level: 2 })?,
				NOW + 61,
			)
			.await,
	];

	assert_eq!(outcomes, [Outcome::Failed; 2]);
	assert_eq!(remembered, 0);
	assert_eq!(notifier.in_flight(), 0);
	assert_eq!(retries, [Outcome::Sent; 2]);
	Ok(())
}

#[tokio::test]
async fn sends_one_digest_at_a_time() -> TestResult {
	let notifier = notifier(Gate::default())?;
	notifier
		.notify(&event("a", Category::Fixed, Signal::Opened)?, NOW)
		.await;

	let (first, second) = tokio::join!(notifier.flush_digest(NOW + HOUR), async {
		while *notifier
			.transport()
			.calls
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			== 0
		{
			tokio::task::yield_now().await;
		}

		// The first is out with a line, and a newer line waits: no second digest may start
		notifier
			.notify(
				&event("b", Category::Fixed, Signal::Opened)?,
				NOW + HOUR + 1,
			)
			.await;
		let second = notifier.flush_digest(NOW + 48 * HOUR).await;
		notifier.transport().release.notify_one();
		Ok::<_, NotifyError>(second)
	});
	let second = second?;
	let waiting = notifier.digest_lines();
	let retried = notifier.flush_digest(NOW + 48 * HOUR).await;

	assert_eq!(first, Some(Outcome::Failed));
	assert_eq!(second, None);
	assert_eq!(waiting, 2);
	assert_eq!(retried, Some(Outcome::Sent));
	assert_eq!(
		*notifier
			.transport()
			.calls
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner),
		2
	);
	Ok(())
}

#[tokio::test]
async fn gives_a_waiting_incident_that_turns_unknown_the_day_deadline() -> TestResult {
	let mut settings = settings()?;
	settings.digest = DigestSchedule::new(9, 0, Duration::from_hours(7 * 24))?;
	let notifier = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;

	let waiting = notifier
		.notify(&event("odd", Category::Waiting, Signal::Opened)?, NOW)
		.await;
	let weekly = notifier.digest_due().ok_or("a digest is due")?;
	let unknown = notifier
		.notify(
			&event("odd", Category::UnknownMessage, Signal::Opened)?,
			NOW + 60,
		)
		.await;
	let daily = notifier.digest_due().ok_or("a digest is due")?;

	assert_eq!(waiting, Outcome::QueuedForDigest);
	assert!(weekly > NOW + 24 * HOUR);
	assert_eq!(unknown, Outcome::QueuedForDigest);
	assert!(daily <= NOW + 60 + 24 * HOUR);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn sends_an_unknown_message_within_a_day_even_with_the_clock_set_back() -> TestResult {
	let mut settings = settings()?;
	settings.digest = DigestSchedule::new(9, 0, Duration::from_hours(7 * 24))?;
	let notifier = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;

	notifier
		.notify(&event("u", Category::UnknownMessage, Signal::Opened)?, NOW)
		.await;
	// The wall clock goes back ten hours, and stays behind
	let early = notifier.flush_digest(NOW - 10 * HOUR).await;
	tokio::time::advance(Duration::from_hours(24) + Duration::from_secs(1)).await;
	let a_day_later = notifier.flush_digest(NOW - 10 * HOUR).await;

	assert_eq!(early, None);
	assert_eq!(a_day_later, Some(Outcome::Sent));
	Ok(())
}

#[tokio::test]
async fn keeps_reminders_of_open_decisions_however_many_follow() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let ask = |at: usize| -> Result<Event, NotifyError> {
		asking(
			"many",
			decision(
				&format!("d-{at}"),
				ActionClass::A1,
				&[Effect::Changes, Effect::Keeps],
			)?,
		)
	};
	let remind = |at: usize| -> Result<Event, NotifyError> {
		let mut event = ask(at)?;
		event.signal = Signal::Reminder(Reminder::Day);
		Ok(event)
	};

	let first = notifier.notify(&ask(0)?, NOW).await;
	let reminded = notifier.notify(&remind(0)?, NOW + 24 * HOUR).await;
	let mut later = Vec::new();

	for at in 1..=20 {
		later.push(notifier.notify(&ask(at)?, NOW + 25 * HOUR).await);
	}

	let again = notifier.notify(&remind(0)?, NOW + 30 * HOUR).await;
	let asked_again = notifier.notify(&ask(0)?, NOW + 31 * HOUR).await;

	assert_eq!(first, Outcome::Sent);
	assert_eq!(reminded, Outcome::Sent);
	assert!(later.iter().all(|outcome| *outcome == Outcome::Sent));
	assert_eq!(again, Outcome::Deduplicated);
	assert_eq!(asked_again, Outcome::Deduplicated);
	Ok(())
}

#[tokio::test]
async fn sends_digests_and_links_even_with_short_secrets_in_their_fixed_words() -> TestResult {
	let mut settings = settings()?;
	settings.flood_cap = 100;
	let notifier = Notifier::new(
		Recorder::default(),
		settings,
		key()?,
		Redactor::new(["daily", "octarr"]),
	)?;
	let safe = decision("d-1", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?;

	let outage = notifier
		.notify(&event("o", Category::Outage, Signal::Opened)?, NOW)
		.await;
	let asked = notifier.notify(&asking("q", safe)?, NOW).await;
	notifier
		.notify(&event("f", Category::Fixed, Signal::Opened)?, NOW)
		.await;
	let digest = notifier.flush_digest(NOW + HOUR).await;
	let sent = notifier.transport().sent();

	assert_eq!(outage, Outcome::Sent);
	assert_eq!(asked, Outcome::Sent);
	assert_eq!(digest, Some(Outcome::Sent));
	assert_eq!(
		sent[1]
			.buttons()
			.iter()
			.filter(|button| button.acts())
			.count(),
		2
	);
	assert_eq!(sent[2].title(), "[redacted] digest: 1 update");
	Ok(())
}

#[tokio::test]
async fn sends_no_release_name_file_or_path_an_app_reported() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let mut stuck = event("stuck", Category::Outage, Signal::Opened)?;
	stuck.title = "Show.Name.S01E02.1080p.WEB-DL.x264-GROUP is stuck".to_owned();
	stuck.body =
		"Import of /data/media/tv/show/episode.mkv failed: Movie.Title.2019.2160p.mkv".to_owned();
	stuck.page = Some("/healer/items/Show.Name.S01E02.mkv".to_owned());

	notifier.notify(&stuck, NOW).await;
	let sent = notifier.transport().sent();

	assert_eq!(sent[0].title(), "[hidden] is stuck");
	assert_eq!(sent[0].body(), "Import of [hidden] failed: [hidden]");
	assert_eq!(sent[0].click(), "https://octarr.example/");
	Ok(())
}

#[tokio::test]
async fn prints_no_incident_or_decision_of_its_ledger() -> TestResult {
	let notifier = notifier(Recorder::hanging(1))?;
	let ask = asking(
		"private-incident",
		decision(
			"d-private",
			ActionClass::A1,
			&[Effect::Changes, Effect::Keeps],
		)?,
	)?;

	let _ = tokio::time::timeout(Duration::from_millis(1), notifier.notify(&ask, NOW)).await;
	notifier
		.notify(&event("private-two", Category::Fixed, Signal::Opened)?, NOW)
		.await;
	let printed = format!("{:?}", notifier.lock().ledger);

	assert!(!printed.contains("private"), "{printed}");
	Ok(())
}

/// A transport whose second send waits for its release and then goes through. Every other send
/// goes through at once.
#[derive(Debug, Default)]
struct Late {
	release: Notify,
	calls: std::sync::Mutex<usize>,
}

impl NotifyTransport for Late {
	fn send<'a>(&'a self, _: &'a Notification) -> BoxFuture<'a, Result<(), TransportError>> {
		Box::pin(async move {
			let held = {
				let mut calls = self
					.calls
					.lock()
					.unwrap_or_else(std::sync::PoisonError::into_inner);
				*calls += 1;
				*calls == 2
			};

			if held {
				self.release.notified().await;
			}

			Ok(())
		})
	}
}

#[tokio::test]
async fn never_lets_a_late_delivery_reopen_an_incident_that_ended() -> TestResult {
	let notifier = notifier(Late::default())?;
	let down = event("late", Category::Outage, Signal::Opened)?;
	let escalated = event("late", Category::Outage, Signal::Escalated { level: 1 })?;
	let ended = event("late", Category::Outage, Signal::Resolved)?;

	let opened = notifier.notify(&down, NOW).await;
	let (escalation, resolution) = tokio::join!(notifier.notify(&escalated, NOW + 1), async {
		while notifier.in_flight() == 0 {
			tokio::task::yield_now().await;
		}

		// The end is told while the step up is still on its way
		let resolution = notifier.notify(&ended, NOW + 2).await;
		notifier.transport().release.notify_one();
		resolution
	});
	let due = notifier.digest_due().ok_or("a digest is due")?;
	let digest = notifier.flush_digest(due).await;
	let ended_again = notifier.notify(&ended, due + 1).await;
	let back_later = notifier.notify(&down, due + 2 * 24 * HOUR).await;

	assert_eq!(opened, Outcome::Sent);
	assert_eq!(escalation, Outcome::Sent);
	assert_eq!(resolution, Outcome::QueuedForDigest);
	assert_eq!(digest, Some(Outcome::Sent));
	assert_eq!(ended_again, Outcome::Deduplicated);
	assert_eq!(back_later, Outcome::Sent);
	Ok(())
}

#[tokio::test]
async fn keeps_an_open_decision_however_many_newer_ones_follow() -> TestResult {
	let mut settings = settings()?;
	settings.flood_cap = 1_000;
	let notifier = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;
	let ask = |at: usize| -> Result<Event, NotifyError> {
		asking(
			"crowd",
			decision(
				&format!("d-{at}"),
				ActionClass::A1,
				&[Effect::Changes, Effect::Keeps],
			)?,
		)
	};
	let mut remind = ask(0)?;
	remind.signal = Signal::Reminder(Reminder::Day);

	notifier.notify(&ask(0)?, NOW).await;
	let reminded = notifier.notify(&remind, NOW + 24 * HOUR).await;

	for at in 1..=100 {
		notifier.notify(&ask(at)?, NOW + 25 * HOUR).await;
	}

	let again = notifier.notify(&remind, NOW + 30 * HOUR).await;
	let asked_again = notifier.notify(&ask(0)?, NOW + 31 * HOUR).await;

	assert_eq!(reminded, Outcome::Sent);
	assert_eq!(again, Outcome::Deduplicated);
	assert_eq!(asked_again, Outcome::Deduplicated);
	Ok(())
}

#[tokio::test]
async fn keeps_every_open_incident_past_its_bound() -> TestResult {
	let mut settings = settings()?;
	settings.incidents_max = 2;
	let notifier = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;
	let down = |key: &str| event(key, Category::Outage, Signal::Opened);

	for (at, key) in (0..).zip(["a", "b", "c", "d"]) {
		notifier.notify(&down(key)?, NOW + at).await;
	}

	let again = [
		notifier.notify(&down("a")?, NOW + HOUR).await,
		notifier.notify(&down("b")?, NOW + HOUR).await,
	];

	assert_eq!(notifier.remembered(), 4);
	assert_eq!(again, [Outcome::Deduplicated; 2]);
	Ok(())
}

#[tokio::test]
async fn sends_a_decision_whose_route_holds_a_short_secret() -> TestResult {
	let notifier = Notifier::new(
		Recorder::default(),
		settings()?,
		key()?,
		Redactor::new(["dec"]),
	)?;
	let ask = asking(
		"short",
		decision("d-1", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?,
	)?;

	let outcome = notifier.notify(&ask, NOW).await;
	let sent = notifier.transport().sent();

	assert_eq!(outcome, Outcome::Sent);
	assert_eq!(sent[0].click(), "https://octarr.example/decisions/d-1");
	assert_eq!(
		sent[0]
			.buttons()
			.iter()
			.filter(|button| button.acts())
			.count(),
		2
	);
	Ok(())
}

#[tokio::test]
async fn sends_the_category_and_home_for_a_release_it_cannot_tell_apart() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let mut stuck = event("spaced", Category::Outage, Signal::Opened)?;
	stuck.title = "Sample Film 2025 1080p WEB-DL".to_owned();
	stuck.body = "[hidden]Sample.mkv".to_owned();
	stuck.page = Some("/items?file=Sample%20Film%2Emkv".to_owned());

	let outcome = notifier.notify(&stuck, NOW).await;
	let sent = notifier.transport().sent();

	assert_eq!(outcome, Outcome::Sent);
	assert_eq!(sent[0].title(), "Unreachable");
	assert_eq!(sent[0].body(), "The details are on the octarr pages.");
	assert_eq!(sent[0].click(), "https://octarr.example/");
	Ok(())
}

#[tokio::test]
async fn points_a_page_shaped_as_a_one_tap_route_at_the_home_page() -> TestResult {
	let notifier = notifier(Recorder::default())?;
	let mut down = event("tapped", Category::Outage, Signal::Opened)?;
	down.page = Some("/decisions/d-1/tap/x".to_owned());

	let outcome = notifier.notify(&down, NOW).await;
	let sent = notifier.transport().sent();

	assert_eq!(outcome, Outcome::Sent);
	assert_eq!(sent[0].click(), "https://octarr.example/");
	Ok(())
}

#[tokio::test]
async fn records_the_category_a_held_message_tells_despite_a_repeat_meanwhile() -> TestResult {
	let notifier = notifier(Late::default())?;
	let down = event("moved", Category::Outage, Signal::Opened)?;
	let locked = event("moved", Category::SafeMode, Signal::Opened)?;

	let opened = notifier.notify(&down, NOW).await;
	let (moved, repeat) = tokio::join!(notifier.notify(&locked, NOW + 1), async {
		while notifier.in_flight() == 0 {
			tokio::task::yield_now().await;
		}

		// The same news again while it is on its way
		let repeat = notifier.notify(&locked, NOW + 2).await;
		notifier.transport().release.notify_one();
		repeat
	});
	let after = notifier.notify(&locked, NOW + 3).await;

	assert_eq!(opened, Outcome::Sent);
	assert_eq!(moved, Outcome::Sent);
	assert_eq!(repeat, Outcome::Deduplicated);
	assert_eq!(after, Outcome::Deduplicated);
	Ok(())
}

#[tokio::test]
async fn keeps_an_ended_incident_a_message_is_still_on_its_way_for() -> TestResult {
	let mut settings = settings()?;
	settings.incidents_max = 1;
	let notifier = Notifier::new(Late::default(), settings, key()?, Redactor::default())?;
	let down = event("first", Category::Outage, Signal::Opened)?;

	let opened = notifier.notify(&down, NOW).await;
	let escalated = event("first", Category::Outage, Signal::Escalated { level: 1 })?;
	let (escalation, held) = tokio::join!(notifier.notify(&escalated, NOW + 1), async {
		while notifier.in_flight() == 0 {
			tokio::task::yield_now().await;
		}

		// It ends, and a newer incident would take its place, while the step up is out
		let _ = notifier
			.notify(
				&event("first", Category::Outage, Signal::Resolved)?,
				NOW + 2,
			)
			.await;
		let _ = notifier
			.notify(&event("second", Category::Outage, Signal::Opened)?, NOW + 3)
			.await;
		notifier.transport().release.notify_one();
		Ok::<_, NotifyError>(())
	});
	held?;
	let back_later = notifier.notify(&down, NOW + 2 * 24 * HOUR).await;

	assert_eq!(opened, Outcome::Sent);
	assert_eq!(escalation, Outcome::Sent);
	assert_eq!(notifier.remembered(), 2);
	assert_eq!(back_later, Outcome::Sent);
	Ok(())
}

#[tokio::test]
async fn takes_a_repeat_of_a_reopening_on_its_way_for_no_flap() -> TestResult {
	let notifier = notifier(Late::default())?;
	let down = event("again", Category::Outage, Signal::Opened)?;
	let locked = event("again", Category::SafeMode, Signal::Opened)?;
	let later = NOW + 2 * 24 * HOUR;

	let opened = notifier.notify(&down, NOW).await;
	notifier
		.notify(
			&event("again", Category::Outage, Signal::Resolved)?,
			NOW + 1,
		)
		.await;
	let (reopened, repeat) = tokio::join!(notifier.notify(&locked, later), async {
		while notifier.in_flight() == 0 {
			tokio::task::yield_now().await;
		}

		// The reopening is on its way: this is a repeat of it, not a flap of what ended
		let repeat = notifier.notify(&locked, later + 1).await;
		notifier.transport().release.notify_one();
		repeat
	});
	let after = notifier.notify(&locked, later + 2).await;

	assert_eq!(opened, Outcome::Sent);
	assert_eq!(reopened, Outcome::Sent);
	assert_eq!(repeat, Outcome::Deduplicated);
	assert_eq!(after, Outcome::Deduplicated);
	Ok(())
}
