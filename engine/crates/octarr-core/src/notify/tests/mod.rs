//! The notifier's tests: links, the redactor, buttons and routing in memory, then delivery
//! through the mock ntfy.

mod answers;
mod buttons;
mod delivery;
mod link;
mod redact;
mod routing;

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use super::*;
use crate::service::BoxFuture;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A moment in 2030, in Unix seconds: 08:00 UTC on a Tuesday.
const NOW: i64 = 1_893_484_800;

const HOUR: i64 = 60 * 60;

const BASE: &str = "https://octarr.example";

/// 32 bytes as varied as random ones, so tests sign alike every run.
const KEY_BYTES: [u8; 32] = [
	0x3a, 0x91, 0x0c, 0xf4, 0x57, 0xe2, 0x18, 0xb6, 0x6d, 0x29, 0xc3, 0x84, 0x7f, 0x05, 0xda, 0x42,
	0x9e, 0x31, 0x67, 0xab, 0x10, 0xfd, 0x58, 0x2c, 0x93, 0x4e, 0xb1, 0x76, 0x0f, 0xe8, 0x25, 0xc9,
];

/// A transport that keeps what it is handed, fails the next sends as it is told, and can be
/// told to hang on the next sends until the future is dropped.
#[derive(Debug, Default)]
struct Recorder {
	sent: Mutex<Vec<Notification>>,
	failures: Mutex<VecDeque<TransportError>>,
	hangs: Mutex<usize>,
	calls: Mutex<usize>,
}

impl Recorder {
	fn failing(failures: &[TransportError]) -> Self {
		Self {
			failures: Mutex::new(failures.iter().copied().collect()),
			..Self::default()
		}
	}

	fn hanging(sends: usize) -> Self {
		Self {
			hangs: Mutex::new(sends),
			..Self::default()
		}
	}

	fn sent(&self) -> Vec<Notification> {
		self.sent
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.clone()
	}

	fn calls(&self) -> usize {
		*self.calls.lock().unwrap_or_else(PoisonError::into_inner)
	}
}

impl NotifyTransport for Recorder {
	fn send<'a>(
		&'a self,
		notification: &'a Notification,
	) -> BoxFuture<'a, Result<(), TransportError>> {
		Box::pin(async move {
			*self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;

			let hang = {
				let mut hangs = self.hangs.lock().unwrap_or_else(PoisonError::into_inner);
				let hang = *hangs > 0;
				*hangs = hangs.saturating_sub(1);
				hang
			};

			if hang {
				std::future::pending::<()>().await;
			}

			if let Some(failure) = self
				.failures
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.pop_front()
			{
				return Err(failure);
			}

			self.sent
				.lock()
				.unwrap_or_else(PoisonError::into_inner)
				.push(notification.clone());
			Ok(())
		})
	}
}

fn key() -> Result<TapKey, NotifyError> {
	TapKey::new(KEY_BYTES)
}

fn settings() -> Result<Settings, NotifyError> {
	Ok(Settings::new(BaseUrl::parse(BASE)?))
}

/// A notifier over `transport` with the default settings and no configured secret.
fn notifier<T: NotifyTransport>(transport: T) -> Result<Notifier<T>, NotifyError> {
	Notifier::new(transport, settings()?, key()?, Redactor::default())
}

fn incident(key: &str) -> Result<IncidentKey, NotifyError> {
	IncidentKey::new(key)
}

fn event(key: &str, category: Category, signal: Signal) -> Result<Event, NotifyError> {
	Ok(Event::new(
		incident(key)?,
		category,
		signal,
		&format!("Something about {key}"),
	))
}

/// A decision of `class` whose choices have `effects`, the first recommended.
fn decision(id: &str, class: ActionClass, effects: &[Effect]) -> Result<Decision, NotifyError> {
	let choices = effects
		.iter()
		.enumerate()
		.map(|(at, effect)| Choice::new(&format!("choice-{at}"), &format!("Answer {at}"), *effect))
		.collect::<Result<Vec<_>, _>>()?;

	Decision::new(id, class, choices)
}

/// An event that asks `decision`.
fn asking(key: &str, decision: Decision) -> Result<Event, NotifyError> {
	let mut event = event(key, Category::Decision, Signal::Opened)?;
	event.decision = Some(decision);
	Ok(event)
}
