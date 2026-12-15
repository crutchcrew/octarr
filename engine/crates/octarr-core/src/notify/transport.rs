//! What carries a notification to the phone.
//!
//! The head does not depend on the tentacles, so it names what it needs here and the engine
//! hands it an implementation over the ntfy tentacle. Tests hand it one over the mock ntfy.

use crate::service::BoxFuture;

use super::message::Notification;

/// Why a transport did not deliver. It holds no text: an error from ntfy can repeat the message,
/// and the message is not to be logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
	/// It may work on a later try: the server was unreachable, busy or failing.
	Retryable,
	/// It will not work as it is: the message or the credential was refused.
	Permanent,
}

/// Sends one notification.
pub trait NotifyTransport: Send + Sync {
	/// Sends `notification`. A transport sends it once per call and leaves retrying to the
	/// notifier. The message's sequence id makes a repeat replace the first on the phone.
	fn send<'a>(
		&'a self,
		notification: &'a Notification,
	) -> BoxFuture<'a, Result<(), TransportError>>;
}

impl<T: NotifyTransport + ?Sized> NotifyTransport for std::sync::Arc<T> {
	fn send<'a>(
		&'a self,
		notification: &'a Notification,
	) -> BoxFuture<'a, Result<(), TransportError>> {
		(**self).send(notification)
	}
}
