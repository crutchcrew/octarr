//! Runs a service's code where a panic stays its own.

use std::future::Future;

use tokio::runtime::Handle;
use tokio::task::JoinHandle;

/// Why a service's task gave no value. What a panic said is not kept: it can quote anything the
/// code held, and the log and the page need only that it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
	Panicked,
	Cancelled,
}

/// A task that is aborted when the one waiting for it stops waiting: a request whose client went
/// away, or a summary past its deadline, takes the service's work for it along.
struct Owned<T>(JoinHandle<T>);

impl<T> Drop for Owned<T> {
	fn drop(&mut self) {
		self.0.abort();
	}
}

/// Starts `work` on a task of its own on the runtime of `on`, at once, and gives what waits for
/// its value. A panic unwinds that task alone: the caller, the connection it serves and every
/// other request go on. Several started one after the other run together.
pub(super) fn isolated<T, F>(
	on: &Handle,
	work: F,
) -> impl Future<Output = Result<T, Failure>> + Send + use<T, F>
where
	T: Send + 'static,
	F: Future<Output = T> + Send + 'static,
{
	let mut task = Owned(on.spawn(work));

	async move {
		(&mut task.0).await.map_err(|error| {
			if error.is_panic() {
				Failure::Panicked
			} else {
				Failure::Cancelled
			}
		})
	}
}
