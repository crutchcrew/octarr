//! Runs a service's code where a panic stays its own.

use std::any::Any;
use std::future::Future;

use tokio::task::JoinHandle;

/// A task that is aborted when the one waiting for it stops waiting: a request whose client went
/// away takes the service's work for it along.
struct Owned<T>(JoinHandle<T>);

impl<T> Drop for Owned<T> {
	fn drop(&mut self) {
		self.0.abort();
	}
}

/// Starts `work` on a task of its own, at once, and gives what waits for its value, or for the
/// panic's message when it panicked. A panic unwinds that task alone: the caller, the connection
/// it serves and every other request go on. Several started one after the other run together.
pub(super) fn isolated<T: Send + 'static>(
	work: impl Future<Output = T> + Send + 'static,
) -> impl Future<Output = Result<T, String>> + Send {
	let mut task = Owned(tokio::spawn(work));

	async move {
		match (&mut task.0).await {
			Ok(value) => Ok(value),
			Err(error) => match error.try_into_panic() {
				Ok(panic) => Err(message(&*panic).to_owned()),
				Err(_) => Err("the task was cancelled".to_owned()),
			},
		}
	}
}

fn message(panic: &(dyn Any + Send)) -> &str {
	panic
		.downcast_ref::<&str>()
		.copied()
		.or_else(|| panic.downcast_ref::<String>().map(String::as_str))
		.unwrap_or("(no message)")
}
