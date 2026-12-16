use std::sync::atomic::AtomicUsize;

use super::*;

const TTL: Duration = Duration::from_secs(10);

/// An app that answers each key with a number the test sets, after a delay, and counts the
/// requests. The answer is the one set when the request arrives, as with a real app.
#[derive(Default)]
struct App {
	requests: AtomicUsize,
	answer: Mutex<Option<Result<u32, Error>>>,
	delay: Mutex<Duration>,
	/// Requests that are still to break the loader instead of answering.
	breaks: AtomicUsize,
	/// Requests on their way now, and the most there were at one time.
	running: AtomicUsize,
	most: AtomicUsize,
}

impl App {
	fn requests(&self) -> usize {
		self.requests.load(Ordering::Relaxed)
	}

	fn most_at_once(&self) -> usize {
		self.most.load(Ordering::Relaxed)
	}

	fn answer(&self, answer: Result<u32, Error>) {
		*lock(&self.answer) = Some(answer);
	}

	fn cache(self: &Arc<Self>) -> Cache<&'static str, u32> {
		self.cache_for(TTL)
	}

	fn cache_for(self: &Arc<Self>, ttl: Duration) -> Cache<&'static str, u32> {
		let app = Arc::clone(self);

		Cache::new(ttl, move |_key, _deadline| {
			let app = Arc::clone(&app);

			Box::pin(async move {
				app.requests.fetch_add(1, Ordering::Relaxed);
				let delay = *lock(&app.delay);
				let answer = lock(&app.answer).clone().unwrap_or(Ok(1));
				let breaks = app.breaks.load(Ordering::Relaxed);
				let running = app.running.fetch_add(1, Ordering::Relaxed) + 1;

				app.most.fetch_max(running, Ordering::Relaxed);
				sleep(delay).await;
				app.running.fetch_sub(1, Ordering::Relaxed);

				if breaks > 0 {
					app.breaks.store(breaks - 1, Ordering::Relaxed);
					panic!("the loader broke, as the test asked");
				}

				answer
			})
		})
	}
}

fn soon() -> Instant {
	Instant::now() + Duration::from_secs(60)
}

#[tokio::test(start_paused = true)]
async fn keeps_a_value_while_it_is_fresh() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();

	let first = cache.get(&"a", soon()).await?;
	tokio::time::advance(TTL.saturating_sub(Duration::from_millis(1))).await;
	let second = cache.get(&"a", soon()).await?;

	assert_eq!((first, second), (1, 1));
	assert_eq!(app.requests(), 1);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn loads_again_when_the_value_expired() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	cache.get(&"a", soon()).await?;

	tokio::time::advance(TTL).await;
	app.answer(Ok(2));
	let value = cache.get(&"a", soon()).await?;

	assert_eq!(value, 2);
	assert_eq!(app.requests(), 2);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn keeps_each_key_apart() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();

	cache.get(&"a", soon()).await?;
	cache.get(&"b", soon()).await?;
	cache.get(&"a", soon()).await?;

	assert_eq!(app.requests(), 2);
	assert_eq!(cache.stats().keys, 2);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn two_callers_of_one_key_make_one_request() {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(1);
	let cache = app.cache();

	let (first, second, third) = tokio::join!(
		cache.get(&"a", soon()),
		cache.get(&"a", soon()),
		cache.get(&"a", soon())
	);

	assert_eq!((first, second, third), (Ok(1), Ok(1), Ok(1)));
	assert_eq!(app.requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn callers_that_shared_a_request_share_its_error() {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(1);
	app.answer(Err(Error::Connect("refused".to_owned())));
	let cache = app.cache();

	let (first, second) = tokio::join!(cache.get(&"a", soon()), cache.get(&"a", soon()));

	assert_eq!(first, Err(Error::Connect("refused".to_owned())));
	assert_eq!(second, first);
	assert_eq!(app.requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_error_is_not_kept_as_fresh() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	app.answer(Err(Error::Timeout));

	let failed = cache.get(&"a", soon()).await;
	app.answer(Ok(5));
	let value = cache.get(&"a", soon()).await?;

	assert_eq!(failed, Err(Error::Timeout));
	assert_eq!(value, 5);
	assert_eq!(app.requests(), 2);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn keeps_the_last_value_beside_an_error() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	cache.get(&"a", soon()).await?;
	let loaded_at = Instant::now();

	tokio::time::advance(TTL).await;
	app.answer(Err(Error::Timeout));
	let failed = cache.get(&"a", soon()).await;

	assert_eq!(failed, Err(Error::Timeout));
	assert_eq!(
		cache.peek(&"a"),
		Entry {
			value: Some(1),
			error: Some(Error::Timeout),
			loaded_at: Some(loaded_at)
		}
	);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_follower_waits_no_longer_than_its_own_deadline() {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(30);
	let cache = app.cache();
	let short = Instant::now() + Duration::from_secs(2);

	let (leader, follower) = tokio::join!(cache.get(&"a", soon()), cache.get(&"a", short));

	assert_eq!(leader, Ok(1));
	assert_eq!(follower, Err(Error::Timeout));
	assert_eq!(app.requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_load_outlives_the_caller_that_started_it() {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(5);
	let cache = app.cache();

	// The first caller starts the load and is dropped after a second
	let gives_up = tokio::time::timeout(Duration::from_secs(1), cache.get(&"a", soon()));
	let (leader, follower) = tokio::join!(gives_up, cache.get(&"a", soon()));

	assert!(leader.is_err(), "the first caller stopped waiting");
	assert_eq!(follower, Ok(1));
	assert_eq!(
		app.requests(),
		1,
		"the follower shared the load that was on its way"
	);
}

#[tokio::test(start_paused = true)]
async fn a_load_nobody_waits_for_is_still_kept_and_announced() -> Result<(), Error> {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(5);
	let cache = app.cache();
	let changes = cache.changes(&"a");

	let gave_up = tokio::time::timeout(Duration::from_secs(1), cache.get(&"a", soon())).await;
	sleep(Duration::from_secs(5)).await;
	let kept = cache.peek(&"a");
	let value = cache.get(&"a", soon()).await?;

	assert!(gave_up.is_err());
	assert_eq!(kept.value, Some(1));
	assert_eq!(*changes.borrow(), 1);
	assert_eq!(value, 1);
	assert_eq!(app.requests(), 1);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_load_that_runs_out_of_time_is_kept_as_an_error_and_announced() {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(30);
	let cache = app.cache();
	let changes = cache.changes(&"a");
	let short = Instant::now() + Duration::from_secs(2);

	let (leader, follower) = tokio::join!(cache.get(&"a", short), cache.get(&"a", soon()));
	sleep(Duration::from_millis(1)).await;

	assert_eq!(leader, Err(Error::Timeout));
	assert_eq!(
		follower,
		Err(Error::Timeout),
		"the load ran until its starter's deadline"
	);
	assert_eq!(cache.peek(&"a").error, Some(Error::Timeout));
	assert_eq!(*changes.borrow(), 1);
	assert_eq!(app.requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_deadline_that_has_passed_starts_no_load() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();

	let late = cache.get(&"a", Instant::now()).await;
	let requests = app.requests();
	cache.get(&"a", soon()).await?;
	let fresh = cache.get(&"a", Instant::now()).await;

	assert_eq!(late, Err(Error::Timeout));
	assert_eq!(requests, 0);
	assert_eq!(fresh, Ok(1), "a fresh value needs no time");
	assert_eq!(app.requests(), 1);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_load_whose_task_breaks_is_an_error_and_the_next_one_works() {
	let app = Arc::new(App::default());
	app.breaks.store(1, Ordering::Relaxed);
	let cache = app.cache();

	let (first, shared) = tokio::join!(cache.get(&"a", soon()), cache.get(&"a", soon()));
	let second = cache.get(&"a", soon()).await;

	assert!(matches!(first, Err(Error::Reset(_))), "{first:?}");
	assert_eq!(shared, first);
	assert_eq!(second, Ok(1));
	assert_eq!(app.requests(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_asks_after_an_invalidate_does_not_get_an_earlier_load() -> Result<(), Error>
{
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(10);
	let cache = app.cache();

	// The app changes and the value is invalidated while the first load is on its way
	let later = async {
		sleep(Duration::from_secs(1)).await;
		app.answer(Ok(2));
		*lock(&app.delay) = Duration::from_secs(1);
		cache.invalidate(&"a");
		cache.get(&"a", soon()).await
	};
	let (before, after) = tokio::join!(cache.get(&"a", soon()), later);
	let kept = cache.get(&"a", soon()).await?;

	assert_eq!(before, Ok(1), "asked before the invalidate");
	assert_eq!(after, Ok(2), "asked after it");
	assert_eq!(kept, 2);
	assert_eq!(cache.peek(&"a").value, Some(2));
	assert_eq!(app.requests(), 2);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_invalidate_does_not_put_a_second_load_beside_the_first() {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(10);
	let cache = app.cache();

	// Two callers, each after an invalidation of its own, while the first load is on its way
	let after = |seconds| {
		let (app, cache) = (&app, &cache);

		async move {
			sleep(Duration::from_secs(seconds)).await;
			app.answer(Ok(2));
			cache.invalidate(&"a");
			cache.get(&"a", soon()).await
		}
	};
	let (before, second, third) = tokio::join!(cache.get(&"a", soon()), after(1), after(2));

	assert_eq!((before, second, third), (Ok(1), Ok(2), Ok(2)));
	assert_eq!(app.most_at_once(), 1, "one load of the key at a time");
	assert_eq!(app.requests(), 2, "and the two later callers shared one");
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_waits_out_an_earlier_load_keeps_its_own_deadline() {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(10);
	let cache = app.cache();

	let later = async {
		sleep(Duration::from_secs(1)).await;
		cache.invalidate(&"a");
		cache
			.get(&"a", Instant::now() + Duration::from_secs(2))
			.await
	};
	let (before, after) = tokio::join!(cache.get(&"a", soon()), later);

	assert_eq!(before, Ok(1));
	assert_eq!(after, Err(Error::Timeout));
	assert_eq!(app.requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_loader_that_breaks_before_it_gives_a_future_is_an_error_too() {
	let breaks = Arc::new(AtomicUsize::new(1));
	let left = Arc::clone(&breaks);
	let cache: Cache<&'static str, u32> = Cache::new(TTL, move |_key, _deadline| {
		assert!(
			left.swap(0, Ordering::Relaxed) == 0,
			"the loader broke, as the test asked"
		);

		Box::pin(async { Ok(1) })
	});
	let changes = cache.changes(&"a");

	let broken = cache.get(&"a", soon()).await;
	let announced = changes.has_changed().unwrap_or(false);
	let kept = cache.peek(&"a").error;
	let mended = cache.get(&"a", soon()).await;

	assert!(matches!(broken, Err(Error::Reset(_))), "{broken:?}");
	assert!(announced);
	assert_eq!(kept, broken.err());
	assert_eq!(mended, Ok(1));
}

#[tokio::test(start_paused = true)]
async fn invalidate_makes_the_next_get_load() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	cache.get(&"a", soon()).await?;

	cache.invalidate(&"a");
	app.answer(Ok(2));
	let value = cache.get(&"a", soon()).await?;

	assert_eq!(value, 2);
	assert_eq!(app.requests(), 2);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn now_reads_past_a_fresh_value_and_keeps_what_it_read() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	cache.get(&"a", soon()).await?;

	app.answer(Ok(2));
	let now = cache.now(&"a", soon()).await?;
	let kept = cache.get(&"a", soon()).await?;

	assert_eq!((now, kept), (2, 2));
	assert_eq!(app.requests(), 2);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn invalidate_all_makes_the_next_get_of_every_key_load() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	cache.get(&"a", soon()).await?;
	cache.get(&"b", soon()).await?;

	cache.invalidate_all();
	app.answer(Ok(2));
	let a = cache.get(&"a", soon()).await?;
	let b = cache.get(&"b", soon()).await?;

	assert_eq!((a, b), (2, 2));
	assert_eq!(app.requests(), 4);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_load_that_began_before_an_invalidate_is_not_fresh() -> Result<(), Error> {
	let app = Arc::new(App::default());
	*lock(&app.delay) = Duration::from_secs(2);
	let cache = app.cache();
	// The slot must exist for the invalidate to find it
	let _changes = cache.changes(&"a");

	let invalidate = async {
		sleep(Duration::from_secs(1)).await;
		cache.invalidate(&"a");
	};
	let (before, ()) = tokio::join!(cache.get(&"a", soon()), invalidate);
	let after = cache.get(&"a", soon()).await?;

	assert_eq!(before, Ok(1));
	assert_eq!(after, 1);
	assert_eq!(
		app.requests(),
		2,
		"the value loaded across the invalidate was not trusted"
	);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_version_goes_up_only_when_the_value_changes() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	let changes = cache.changes(&"a");
	let mut versions = vec![*changes.borrow()];

	for answer in [
		Ok(1),
		Ok(1),
		Ok(2),
		Err(Error::Timeout),
		Err(Error::Timeout),
		Ok(2),
	] {
		app.answer(answer);
		let _ = cache.get(&"a", soon()).await;
		tokio::time::advance(TTL).await;
		versions.push(*changes.borrow());
	}

	assert_eq!(versions, [0, 1, 1, 2, 3, 3, 4]);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_waiter_wakes_when_the_value_changes() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	let mut changes = cache.changes(&"a");

	let waiter = tokio::spawn(async move {
		let _ = changes.changed().await;
		*changes.borrow()
	});
	cache.get(&"a", soon()).await?;
	let seen = waiter
		.await
		.map_err(|error| Error::Decode(error.to_string()))?;

	assert_eq!(seen, 1);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_poller_runs_only_while_someone_subscribes() {
	let app = Arc::new(App::default());
	let cache = app.cache();
	let every = Duration::from_secs(10);

	let before = app.requests();
	let subscription = cache.subscribe(&"a", every);
	sleep(Duration::from_secs(35)).await;
	let during = app.requests();
	let pollers = cache.stats().pollers;
	drop(subscription);
	sleep(Duration::from_secs(60)).await;
	let after = app.requests();

	assert_eq!(before, 0);
	assert_eq!(during, 4, "at 0, 10, 20 and 30 seconds");
	assert_eq!(pollers, 1);
	assert_eq!(after, 4, "nothing after the subscription was dropped");
	assert_eq!(cache.stats().pollers, 0);
}

#[tokio::test(start_paused = true)]
async fn subscribers_to_one_key_share_one_poller() {
	let app = Arc::new(App::default());
	let cache = app.cache();
	let every = Duration::from_secs(10);

	let first = cache.subscribe(&"a", every);
	let second = cache.subscribe(&"a", every);
	sleep(Duration::from_secs(25)).await;
	let both = app.requests();
	let pollers = cache.stats().pollers;
	drop(first);
	sleep(Duration::from_secs(20)).await;
	let one = app.requests();
	drop(second);
	sleep(Duration::from_secs(60)).await;
	let none = app.requests();

	assert_eq!(pollers, 1);
	assert_eq!(both, 3, "one request per tick, not one per subscriber");
	assert_eq!(
		one, 5,
		"the poller kept running for the subscriber that was left"
	);
	assert_eq!(none, 5);
}

#[tokio::test(start_paused = true)]
async fn the_poller_slows_down_when_the_subscriber_that_wanted_it_fast_leaves() {
	let app = Arc::new(App::default());
	let cache = app.cache_for(Duration::from_secs(1));

	let slow = cache.subscribe(&"a", Duration::from_secs(40));
	let fast = cache.subscribe(&"a", Duration::from_secs(10));
	sleep(Duration::from_secs(35)).await;
	let with_both = app.requests();
	drop(fast);
	sleep(Duration::from_secs(90)).await;
	let with_slow = app.requests();
	drop(slow);

	assert_eq!(with_both, 4, "at 0, 10, 20 and 30 seconds");
	assert_eq!(
		with_slow, 6,
		"then at 70 and 110 seconds: 40 after the poll before"
	);
}

#[tokio::test(start_paused = true)]
async fn a_faster_subscriber_that_joins_during_a_wait_shortens_it() {
	let app = Arc::new(App::default());
	let cache = app.cache_for(Duration::from_secs(1));

	let _slow = cache.subscribe(&"a", Duration::from_secs(40));
	sleep(Duration::from_secs(5)).await;
	let alone = app.requests();
	let _fast = cache.subscribe(&"a", Duration::from_secs(10));
	sleep(Duration::from_secs(6)).await;
	let joined = app.requests();
	sleep(Duration::from_secs(20)).await;
	let later = app.requests();

	assert_eq!(alone, 1, "at 0 seconds");
	assert_eq!(joined, 2, "at 10 seconds, not at 40");
	assert_eq!(later, 4, "then at 20 and 30 seconds");
}

#[tokio::test(start_paused = true)]
async fn a_change_of_pace_that_ties_with_the_end_of_a_wait_is_read_first() {
	// Without the order in the poller's wait, which of the two it takes is drawn at random, so
	// one round would pass half the time. Enough rounds leave no chance of that
	for round in 0..32 {
		let app = Arc::new(App::default());
		let cache = app.cache_for(Duration::from_secs(1));
		let _slow = cache.subscribe(&"a", Duration::from_secs(40));
		let fast = cache.subscribe(&"a", Duration::from_secs(10));
		// The fast subscriber leaves a moment before the poller's wait of 10 seconds ends
		let leaves = tokio::spawn(async move {
			sleep(Duration::from_millis(9_999)).await;
			drop(fast);
		});
		sleep(Duration::from_secs(1)).await;

		// One step over both moments: the clock's timers fire in the order of their times, so
		// the subscriber is gone and the wait has ended before the poller runs again
		tokio::time::advance(Duration::from_secs(9)).await;
		sleep(Duration::from_secs(29)).await;
		let before_slow_is_due = app.requests();
		sleep(Duration::from_secs(2)).await;
		let after = app.requests();

		assert!(leaves.is_finished());
		assert_eq!(
			(before_slow_is_due, after),
			(1, 2),
			"round {round}: at 0 and at 40 seconds, not at 10"
		);
	}
}

#[tokio::test(start_paused = true)]
async fn a_subscription_that_finds_the_poller_ended_starts_it_again() {
	let app = Arc::new(App::default());
	let cache = app.cache_for(Duration::from_secs(1));
	let every = Duration::from_secs(10);

	let first = cache.subscribe(&"a", every);
	sleep(Duration::from_secs(5)).await;
	// The poller's task ends, as it would if it were cut short
	if let Some(poller) = lock(&cache.slot(&"a").poller).as_ref() {
		poller.task.abort();
	}
	sleep(Duration::from_millis(1)).await;
	let second = cache.subscribe(&"a", every);
	sleep(Duration::from_secs(25)).await;
	let restarted = app.requests();
	drop(first);
	sleep(Duration::from_secs(20)).await;
	let kept = app.requests();
	drop(second);
	sleep(Duration::from_secs(60)).await;

	assert_eq!(restarted, 4, "at 0, then again at 5, 15 and 25 seconds");
	assert_eq!(
		kept, 6,
		"the first subscription left and the second still held the poller"
	);
	assert_eq!(app.requests(), 6);
	assert_eq!(cache.stats().pollers, 0);
}

#[tokio::test(start_paused = true)]
async fn the_poller_goes_on_after_a_load_breaks() {
	let app = Arc::new(App::default());
	app.breaks.store(1, Ordering::Relaxed);
	let cache = app.cache_for(Duration::from_secs(1));

	let subscription = cache.subscribe(&"a", Duration::from_secs(10));
	sleep(Duration::from_secs(25)).await;

	assert_eq!(app.requests(), 3, "at 0, 10 and 20 seconds");
	assert_eq!(subscription.latest().value, Some(1));
	assert_eq!(subscription.latest().error, None);
}

#[tokio::test(start_paused = true)]
async fn the_poller_makes_no_request_while_the_value_is_fresh() {
	let app = Arc::new(App::default());
	let cache = app.cache();

	// Asked for every 4 seconds, loaded once per 10 second time to live: at 0, 12 and 24
	let _subscription = cache.subscribe(&"a", Duration::from_secs(4));
	sleep(Duration::from_secs(30)).await;

	assert_eq!(app.requests(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_poller_and_a_service_that_ask_for_one_key_share_its_requests() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let cache = app.cache();
	let _subscription = cache.subscribe(&"a", TTL);

	// The service asks every 5 seconds while the poller asks every 10
	for _ in 0..6 {
		sleep(Duration::from_secs(5)).await;
		cache.get(&"a", soon()).await?;
	}

	assert_eq!(
		app.requests(),
		4,
		"one per time to live: at 0, 10, 20 and 30 seconds"
	);
	Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_subscriber_sees_each_change() {
	let app = Arc::new(App::default());
	let cache = app.cache();
	let mut subscription = cache.subscribe(&"a", TTL);

	subscription.changed().await;
	let first = subscription.latest().value;
	app.answer(Ok(7));
	subscription.changed().await;
	let second = subscription.latest().value;
	app.answer(Err(Error::Timeout));
	subscription.changed().await;
	let third = subscription.latest();

	assert_eq!((first, second), (Some(1), Some(7)));
	assert_eq!((third.value, third.error), (Some(7), Some(Error::Timeout)));
	assert_eq!(subscription.version(), 3);
}

#[tokio::test(start_paused = true)]
async fn drops_keys_nobody_uses_when_there_are_many() -> Result<(), Error> {
	let app = Arc::new(App::default());
	let app_for_loader = Arc::clone(&app);
	let cache: Cache<usize, u32> = Cache::new(TTL, move |_key, _deadline| {
		let app = Arc::clone(&app_for_loader);
		Box::pin(async move {
			app.requests.fetch_add(1, Ordering::Relaxed);
			Ok(1)
		})
	});

	for key in 0..PRUNE_ABOVE {
		cache.get(&key, soon()).await?;
	}
	tokio::time::advance(TTL).await;
	cache.get(&usize::MAX, soon()).await?;

	assert_eq!(cache.stats().keys, 1);
	Ok(())
}
