use super::*;

const T0: Timestamp = Timestamp::from_unix_seconds(1_800_000_000);
const SEED: u64 = 0x5EED;

fn at(seconds: u64) -> Timestamp {
	T0.saturating_add(Duration::from_secs(seconds))
}

fn minutes(count: u64) -> u64 {
	count * 60
}

fn record(seconds: u64, indexers: &[u32]) -> SearchRecord {
	SearchRecord {
		started_at: at(seconds),
		indexers: indexers.iter().copied().map(IndexerId).collect(),
	}
}

fn up(id: u32) -> IndexerStatus {
	IndexerStatus::available(IndexerId(id))
}

fn situation<'a>(
	now: Timestamp,
	history: &'a SearchLedger,
	indexers: &'a [IndexerStatus],
) -> Situation<'a> {
	Situation {
		now,
		history,
		indexers,
		active_downloads: 0,
		in_flight: false,
		seed: SEED,
	}
}

static EMPTY: SearchLedger = SearchLedger::new();

/// Checks `policy` at `now` against a ledger of `history`.
fn check(
	policy: &PacingPolicy,
	now: Timestamp,
	history: &[SearchRecord],
	indexers: &[IndexerStatus],
) -> Result<Clearance, Pause> {
	let pacing = pacing(policy.clone());
	let ledger = SearchLedger::from_history(&pacing, history);
	pacing.check(&situation(now, &ledger, indexers))
}

/// A policy with no gap between searches, so each test sees only the limit it is about.
fn unspaced() -> PacingPolicy {
	PacingPolicy {
		spacing: Duration::ZERO,
		jitter: Duration::ZERO,
		..PacingPolicy::default()
	}
}

fn pacing(policy: PacingPolicy) -> Pacing {
	Pacing::new(policy).unwrap_or_default()
}

#[test]
fn the_defaults_are_the_documented_ones_and_valid() {
	let policy = PacingPolicy::default();

	let checked = Pacing::new(policy.clone());

	assert_eq!(checked, Ok(Pacing::default()));
	assert_eq!(policy.hourly_cap, 20);
	assert_eq!(policy.daily_cap, 200);
	assert_eq!(
		policy.indexer_bucket,
		Bucket {
			burst: 5,
			per_hour: 20
		}
	);
	assert_eq!(policy.active_downloads_cap, 10);
	assert_eq!(policy.outage_escalation, Duration::from_mins(30));
}

#[test]
fn a_policy_that_would_stop_every_search_is_refused() {
	let zero_hourly = PacingPolicy {
		hourly_cap: 0,
		..PacingPolicy::default()
	};
	let mut zero_override = PacingPolicy::default();
	zero_override.indexer_buckets.insert(
		IndexerId(3),
		Bucket {
			burst: 1,
			per_hour: 0,
		},
	);
	let inverted = PacingPolicy {
		hourly_cap: 50,
		daily_cap: 40,
		..PacingPolicy::default()
	};
	let no_delay = PacingPolicy {
		outage_escalation: Duration::ZERO,
		..PacingPolicy::default()
	};

	assert_eq!(
		Pacing::new(zero_hourly),
		Err(PacingError::Zero {
			field: "hourly_cap"
		})
	);
	assert_eq!(
		Pacing::new(zero_override),
		Err(PacingError::Zero {
			field: "indexer_buckets.per_hour"
		})
	);
	assert_eq!(
		Pacing::new(inverted),
		Err(PacingError::HourlyAboveDaily {
			hourly: 50,
			daily: 40
		})
	);
	assert_eq!(Pacing::new(no_delay), Err(PacingError::NoEscalationDelay));
	assert!(
		PacingError::Zero { field: "daily_cap" }
			.to_string()
			.contains("daily_cap")
	);
}

#[test]
fn a_clear_moment_charges_every_available_indexer() {
	let indexers = [up(2), up(1), up(2)];

	let result = check(&PacingPolicy::default(), T0, &[], &indexers);

	assert_eq!(
		result,
		Ok(Clearance {
			charge: vec![IndexerId(1), IndexerId(2)]
		})
	);
}

#[test]
fn a_running_search_holds_the_next_back() {
	let indexers = [up(1)];
	let busy = Situation {
		in_flight: true,
		..situation(T0, &EMPTY, &indexers)
	};

	let result = Pacing::default().check(&busy);

	assert_eq!(result, Err(Pause::InFlight));
	assert_eq!(Pause::InFlight.resume_at(), None);
}

#[test]
fn a_download_client_over_its_cap_pauses_searching() {
	let indexers = [up(1)];
	let cases = [(10, true), (11, false)];

	for (active, clear) in cases {
		let load = Situation {
			active_downloads: active,
			..situation(T0, &EMPTY, &indexers)
		};
		let result = Pacing::default().check(&load);
		if clear {
			assert!(result.is_ok(), "{active}");
		} else {
			assert_eq!(
				result,
				Err(Pause::ActiveDownloadsAtCap {
					active: 11,
					cap: 10
				})
			);
		}
	}
}

#[test]
fn a_disabled_indexer_is_left_out_and_not_charged() {
	let backed_off = IndexerStatus {
		disabled_until: Some(at(600)),
		..up(1)
	};
	let unhealthy = IndexerStatus {
		healthy: false,
		..up(2)
	};
	let indexers = [backed_off, unhealthy, up(3)];

	let during = check(&PacingPolicy::default(), T0, &[], &indexers);
	let after = check(&PacingPolicy::default(), at(600), &[], &indexers);

	assert_eq!(during.map(|clear| clear.charge), Ok(vec![IndexerId(3)]));
	assert_eq!(
		after.map(|clear| clear.charge),
		Ok(vec![IndexerId(1), IndexerId(3)])
	);
}

#[test]
fn a_disabled_indexers_bucket_is_not_spent() {
	let pacing = pacing(unspaced());
	let indexers = [
		IndexerStatus {
			disabled_until: Some(at(minutes(600))),
			..up(1)
		},
		up(2),
	];
	let mut history = Vec::new();
	let mut ledger = SearchLedger::new();

	for minute in 0..5 {
		let now = at(minutes(minute));
		let result = pacing.check(&situation(now, &ledger, &indexers));
		let Ok(clearance) = result else {
			panic!("minute {minute}: {result:?}");
		};
		let record = SearchRecord {
			started_at: now,
			indexers: clearance.charge,
		};
		ledger.record(&pacing, &record);
		history.push(record);
	}

	assert!(history.iter().all(|r| r.indexers == [IndexerId(2)]));
	assert_eq!(
		ledger.token_back_at(IndexerId(1), Bucket::default(), at(minutes(5))),
		None
	);
}

#[test]
fn every_indexer_down_for_thirty_minutes_escalates() {
	let down = |id, since| IndexerStatus {
		disabled_until: Some(at(minutes(90))),
		down_since: Some(at(minutes(since))),
		..up(id)
	};
	let unhealthy = IndexerStatus {
		healthy: false,
		down_since: Some(at(minutes(5))),
		..up(3)
	};
	let indexers = [down(1, 0), down(2, 10), unhealthy];
	let cases = [(39, false), (40, true)];

	for (minute, escalate) in cases {
		let result = check(
			&PacingPolicy::default(),
			at(minutes(minute)),
			&[],
			&indexers,
		);
		assert_eq!(
			result,
			Err(Pause::AllIndexersDisabled {
				since: at(minutes(10)),
				outage: Duration::from_mins(minute - 10),
				escalate,
				resume_at: Some(at(minutes(90))),
			}),
			"minute {minute}"
		);
	}
}

#[test]
fn an_outage_whose_start_was_not_seen_does_not_escalate() {
	let indexers = [IndexerStatus {
		healthy: false,
		..up(1)
	}];

	let result = check(&PacingPolicy::default(), at(minutes(120)), &[], &indexers);

	assert_eq!(
		result,
		Err(Pause::AllIndexersDisabled {
			since: at(minutes(120)),
			outage: Duration::ZERO,
			escalate: false,
			resume_at: None,
		})
	);
}

#[test]
fn no_indexer_at_all_pauses() {
	let result = check(&PacingPolicy::default(), T0, &[], &[]);

	assert_eq!(result, Err(Pause::NoIndexers));
}

#[test]
fn the_hourly_cap_holds_over_a_rolling_hour() {
	let policy = PacingPolicy {
		hourly_cap: 3,
		indexer_bucket: Bucket {
			burst: 100,
			per_hour: 100,
		},
		..unspaced()
	};
	let history = [record(0, &[1]), record(600, &[1]), record(1200, &[1])];
	let indexers = [up(1)];

	let full = check(&policy, at(3599), &history, &indexers);
	let freed = check(&policy, at(3600), &history, &indexers);

	assert_eq!(
		full,
		Err(Pause::HourlyCap {
			resume_at: Resume::At(at(3600))
		})
	);
	assert!(freed.is_ok());
}

#[test]
fn the_daily_cap_holds_over_a_rolling_day() {
	let policy = PacingPolicy {
		hourly_cap: 2,
		daily_cap: 4,
		indexer_bucket: Bucket {
			burst: 100,
			per_hour: 100,
		},
		..unspaced()
	};
	let hours = |h: u64| h * 3600;
	let history = [
		record(hours(0), &[1]),
		record(hours(2), &[1]),
		record(hours(4), &[1]),
		record(hours(6), &[1]),
	];
	let indexers = [up(1)];

	let full = check(&policy, at(hours(23)), &history, &indexers);
	let freed = check(&policy, at(hours(24)), &history, &indexers);

	assert_eq!(
		full,
		Err(Pause::DailyCap {
			resume_at: Resume::At(at(hours(24)))
		})
	);
	assert!(freed.is_ok());
}

#[test]
fn the_daily_cap_is_reported_before_the_hourly_cap() {
	let policy = PacingPolicy {
		hourly_cap: 2,
		daily_cap: 2,
		..unspaced()
	};
	let history = [record(0, &[1]), record(60, &[1])];
	let indexers = [up(1)];

	let result = check(&policy, at(120), &history, &indexers);

	assert_eq!(
		result,
		Err(Pause::DailyCap {
			resume_at: Resume::At(at(86_400))
		})
	);
}

#[test]
fn an_indexer_bucket_runs_dry_and_refills() {
	let mut policy = unspaced();
	policy.indexer_buckets.insert(
		IndexerId(2),
		Bucket {
			burst: 2,
			per_hour: 6,
		},
	);
	let history = [record(0, &[1, 2]), record(60, &[1, 2])];
	let indexers = [up(1), up(2)];

	let dry = check(&policy, at(120), &history, &indexers);
	// Six tokens an hour is one every ten minutes, and the refill runs from the first charge.
	let refilled = check(&policy, at(600), &history, &indexers);

	assert_eq!(
		dry,
		Err(Pause::IndexerBudgetExhausted {
			indexer: IndexerId(2),
			resume_at: Resume::At(at(600)),
		})
	);
	assert!(refilled.is_ok());
}

#[test]
fn a_dry_bucket_of_a_disabled_indexer_holds_nothing_back() {
	let policy = PacingPolicy {
		indexer_bucket: Bucket {
			burst: 1,
			per_hour: 1,
		},
		..unspaced()
	};
	let history = [record(0, &[1])];
	let indexers = [
		IndexerStatus {
			disabled_until: Some(at(minutes(60))),
			..up(1)
		},
		up(2),
	];

	let result = check(&policy, at(60), &history, &indexers);

	assert_eq!(result.map(|clear| clear.charge), Ok(vec![IndexerId(2)]));
}

#[test]
fn the_gap_after_a_search_is_jittered_and_stable() {
	let policy = PacingPolicy::default();
	let history = [record(0, &[1])];
	let indexers = [up(1)];
	let resume = next_eligible(T0, Duration::from_mins(2), Duration::from_mins(2), SEED);
	let expected = resume.at().unwrap_or(T0);

	let first = check(&policy, at(1), &history, &indexers);
	let again = check(&policy, at(2), &history, &indexers);
	let after = check(&policy, expected, &history, &indexers);

	assert_eq!(
		first,
		Err(Pause::Spacing {
			resume_at: Resume::At(expected)
		})
	);
	assert_eq!(again, first);
	assert!(after.is_ok());
	assert!(expected >= at(120) && expected <= at(240));
}

#[test]
fn jitter_stays_inside_its_spread_and_varies_with_the_seed() {
	let spread = Duration::from_mins(2);
	let draws: Vec<Duration> = (0..200_u64).map(|seed| jitter(spread, seed, T0)).collect();

	assert!(draws.iter().all(|draw| *draw < spread));
	assert!(draws.iter().any(|draw| *draw < Duration::from_mins(1)));
	assert!(draws.iter().any(|draw| *draw >= Duration::from_mins(1)));
	assert_eq!(jitter(Duration::ZERO, 9, T0), Duration::ZERO);
	assert_eq!(jitter(spread, 9, T0), jitter(spread, 9, T0));
	assert_ne!(jitter(spread, 9, T0), jitter(spread, 9, at(1)));
}

#[test]
fn every_pause_has_a_name_and_says_when_it_can_end() {
	let cases = [
		(Pause::InFlight, "in_flight", None),
		(
			Pause::ActiveDownloadsAtCap { active: 3, cap: 2 },
			"active_downloads_at_cap",
			None,
		),
		(Pause::NoIndexers, "no_indexers", None),
		(
			Pause::AllIndexersDisabled {
				since: T0,
				outage: Duration::ZERO,
				escalate: false,
				resume_at: Some(at(5)),
			},
			"all_indexers_disabled",
			Some(at(5)),
		),
		(
			Pause::DailyCap {
				resume_at: Resume::At(at(1)),
			},
			"daily_cap",
			Some(at(1)),
		),
		(
			Pause::HourlyCap {
				resume_at: Resume::At(at(2)),
			},
			"hourly_cap",
			Some(at(2)),
		),
		(
			Pause::IndexerBudgetExhausted {
				indexer: IndexerId(1),
				resume_at: Resume::At(at(3)),
			},
			"indexer_budget_exhausted",
			Some(at(3)),
		),
		(
			Pause::Spacing {
				resume_at: Resume::At(at(4)),
			},
			"spacing",
			Some(at(4)),
		),
		(
			Pause::ClockBehind {
				resume_at: Resume::OutOfRange,
			},
			"clock_behind",
			None,
		),
	];

	for (pause, name, resume_at) in cases {
		assert_eq!(pause.to_string(), name);
		assert_eq!(pause.resume_at(), resume_at, "{name}");
	}
}

#[test]
fn a_gap_too_long_to_round_is_out_of_range_rather_than_an_overflow() {
	let last = at(0);

	let resume = next_eligible(last, Duration::MAX, Duration::from_mins(2), SEED);

	assert_eq!(resume, Resume::OutOfRange);
	assert!(resume.is_after(Timestamp::from_unix_seconds(i64::MAX)));
}

#[test]
fn a_search_at_the_start_of_the_range_counts_in_its_window() {
	let policy = PacingPolicy {
		hourly_cap: 1,
		..unspaced()
	};
	let first = Timestamp::from_unix_seconds(i64::MIN);
	let history = [SearchRecord {
		started_at: first,
		indexers: vec![IndexerId(1)],
	}];
	let indexers = [up(1)];

	let result = check(
		&policy,
		first.saturating_add(Duration::from_secs(10)),
		&history,
		&indexers,
	);

	assert_eq!(
		result,
		Err(Pause::HourlyCap {
			resume_at: Resume::At(first.saturating_add(Duration::from_hours(1)))
		})
	);
}

#[test]
fn a_cap_that_ends_past_the_range_says_so_instead_of_resuming_now() {
	let policy = PacingPolicy {
		hourly_cap: 1,
		..unspaced()
	};
	let last = Timestamp::from_unix_seconds(i64::MAX);
	let history = [SearchRecord {
		started_at: last.saturating_sub(Duration::from_secs(10)),
		indexers: vec![IndexerId(1)],
	}];
	let indexers = [up(1)];

	let result = check(&policy, last, &history, &indexers);

	assert_eq!(
		result,
		Err(Pause::HourlyCap {
			resume_at: Resume::OutOfRange
		})
	);
	assert_eq!(result.err().and_then(Pause::resume_at), None);
}

#[test]
fn the_ledger_keeps_as_many_start_times_as_the_larger_cap_however_long_it_runs() {
	let pacing = Pacing::default();
	let mut ledger = SearchLedger::new();
	let charge = vec![IndexerId(1), IndexerId(2)];

	// A week of one search a minute.
	for minute in 0..7 * 24 * 60 {
		let record = SearchRecord {
			started_at: at(minutes(minute)),
			indexers: charge.clone(),
		};
		ledger.record(&pacing, &record);
	}

	assert_eq!(ledger.retained(), 200);
	assert_eq!(ledger.last_started(), Some(at(minutes(7 * 24 * 60 - 1))));
}

#[test]
fn a_ledger_built_at_once_matches_one_built_search_by_search() {
	let pacing = Pacing::default();
	let history: Vec<SearchRecord> = (0..400)
		.map(|n| record(n * 337 % 90_000, &[1 + u32::try_from(n % 3).unwrap_or(0)]))
		.collect();
	let mut sorted = history.clone();
	sorted.sort_by_key(|record| record.started_at);

	let at_once = SearchLedger::from_history(&pacing, &history);
	let mut one_by_one = SearchLedger::new();
	for record in &sorted {
		one_by_one.record(&pacing, record);
	}

	assert_eq!(at_once, one_by_one);
}

#[test]
fn rounding_up_the_last_part_second_can_leave_the_range() {
	let first = Timestamp::from_unix_seconds(i64::MIN);
	let last = Timestamp::from_unix_seconds(i64::MAX);
	let second_last = last.saturating_sub(Duration::from_secs(1));

	let from_start = next_eligible(first, Duration::MAX, Duration::ZERO, SEED);
	let and_a_half = Resume::after(second_last, Duration::from_millis(1500));
	let exact = Resume::after(second_last, Duration::from_secs(1));

	assert_eq!(from_start, Resume::OutOfRange);
	assert_eq!(and_a_half, Resume::OutOfRange);
	assert_eq!(exact, Resume::At(last));
}

#[test]
fn many_starts_in_one_second_keep_the_ledger_within_the_larger_cap() {
	let pacing = Pacing::default();
	let history: Vec<SearchRecord> = (0..5000).map(|_| record(0, &[1])).collect();

	let ledger = SearchLedger::from_history(&pacing, &history);

	assert_eq!(ledger.retained(), 200);
}

#[test]
fn a_bucket_that_is_full_again_is_let_go() {
	let pacing = Pacing::default();
	let mut ledger = SearchLedger::new();

	// A thousand indexers, each charged once, an hour apart: each bucket is full long before
	// the next search.
	for n in 0..1000_u32 {
		ledger.record(&pacing, &record(u64::from(n) * 3600, &[n]));
	}

	assert_eq!(ledger.tracked_buckets(), 1);
	assert!(ledger.clock_floor().is_some());
}

#[test]
fn a_clock_that_runs_back_still_counts_every_search_in_the_window() {
	let policy = PacingPolicy {
		hourly_cap: 2,
		daily_cap: 2,
		indexer_bucket: Bucket {
			burst: 100,
			per_hour: 100,
		},
		..unspaced()
	};
	// No bucket is charged, so the caps alone decide.
	let history = [record(0, &[]), record(86_400, &[])];
	let indexers = [up(1)];

	let result = check(&policy, at(1), &history, &indexers);

	assert_eq!(
		result,
		Err(Pause::DailyCap {
			resume_at: Resume::At(at(86_400))
		})
	);
}

#[test]
fn a_clock_behind_a_let_go_bucket_pauses_instead_of_counting_short() {
	let policy = PacingPolicy {
		indexer_bucket: Bucket {
			burst: 1,
			per_hour: 1,
		},
		..unspaced()
	};
	// Indexer 1 is dry after its search at 0 and full again at one hour; the search at two
	// hours lets its checkpoint go.
	let history = [record(0, &[1]), record(7200, &[2])];
	let indexers = [up(1), up(2)];

	let behind = check(&policy, at(1800), &history, &indexers);
	let caught_up = check(&policy, at(7200 + 3600), &history, &indexers);

	assert_eq!(
		behind,
		Err(Pause::ClockBehind {
			resume_at: Resume::At(at(3600))
		})
	);
	assert!(caught_up.is_ok(), "{caught_up:?}");
}

#[test]
fn a_delayed_charge_before_the_clock_floor_is_taken_at_the_floor() {
	let policy = PacingPolicy {
		indexer_bucket: Bucket {
			burst: 1,
			per_hour: 1,
		},
		..unspaced()
	};
	let pacing = pacing(policy);
	let mut ledger = SearchLedger::new();
	// Indexer 1 at 0, indexer 2 at one hour, which lets indexer 1's full bucket go, then the
	// search on indexer 1 from half an hour arrives late.
	for started in [record(0, &[1]), record(3600, &[2]), record(1800, &[1])] {
		ledger.record(&pacing, &started);
	}
	let indexers = [up(1)];

	let result = pacing.check(&situation(at(5400), &ledger, &indexers));

	assert_eq!(ledger.clock_floor(), Some(at(3600)));
	assert_eq!(
		result,
		Err(Pause::IndexerBudgetExhausted {
			indexer: IndexerId(1),
			resume_at: Resume::At(at(7200)),
		})
	);
	assert!(
		pacing
			.check(&situation(at(7200), &ledger, &indexers))
			.is_ok()
	);
}
