//! A caller's own limit on what it sends an app, checked at each send.
//!
//! A service that may send an app only so much wraps its calls in [`gated`]. Every request the
//! tentacles send inside it asks the gate first, at the moment it would go out: a retry, a second
//! request of one call and a load a cache starts on the caller's behalf included. A request the
//! gate refuses is not sent and fails with [`Error::Throttled`](super::Error::Throttled). Calls
//! made outside [`gated`] are not limited.

use std::future::Future;
use std::sync::Arc;

use crate::Instant;

/// What decides whether one more request may be sent now.
pub trait Gate: Send + Sync {
	/// Takes one send now, or says when one may be sent.
	///
	/// # Errors
	///
	/// When one may be sent, if no send may be sent now.
	fn admit(&self) -> Result<(), Instant>;
}

tokio::task_local! {
	static GATE: Arc<dyn Gate>;
}

/// Runs `work` with every request it sends asking `gate` first.
pub async fn gated<F: Future>(gate: Arc<dyn Gate>, work: F) -> F::Output {
	GATE.scope(gate, work).await
}

/// The gate of the calls running now, if they run inside [`gated`].
#[must_use]
pub fn current() -> Option<Arc<dyn Gate>> {
	GATE.try_with(Arc::clone).ok()
}

/// Runs `work` under `gate`, or as it is without one: for a task started on a caller's behalf.
pub async fn within<F: Future>(gate: Option<Arc<dyn Gate>>, work: F) -> F::Output {
	match gate {
		Some(gate) => gated(gate, work).await,
		None => work.await,
	}
}

#[cfg(test)]
mod tests;
