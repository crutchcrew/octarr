//! The HTTP layer every tentacle shares.
//!
//! - One [`Client`] per tentacle over one [`Connector`]. Neither has a timeout of its own: every
//!   call takes a deadline from its caller, and the deadline covers the whole exchange, body
//!   included.
//! - One [`Error`] for every tentacle. No error, log line or `Debug` output holds a credential or a
//!   URL: credentials live in [`Secret`], and an error never carries the URL it was sent to.
//! - A response is read up to a size cap and decoded tolerantly: unknown JSON fields are ignored,
//!   and an enum declared with [`tolerant_enum!`](crate::http::tolerant_enum) keeps a value it
//!   does not know in an `Unknown(String)` variant.
//! - **The write block.** The tentacle that makes a request classes it [`Class::Read`] or
//!   [`Class::Write`], because the HTTP method does not tell: some apps read over `POST`. A write
//!   can only be built with a `WritePermit`. Building and sending a [`Request`] is private to
//!   this crate, so no other crate can class one: it gets each tentacle's typed operations.
//! - **Notifications.** A third class, [`Class::Notify`], is a message handed to a notification
//!   channel such as ntfy. It changes nothing in the media stack, so it needs no permit and the
//!   audit counts it apart from the writes. A client sends one only for a tentacle whose kind is
//!   a channel.
//! - **Pacing.** A caller with a request budget runs its reads in [`pace::paced`]: each request
//!   then waits for a place in its tentacle's window before it is sent.
//! - Every request reports to the [`Audit`]: tentacle, class, method, outcome and duration, and
//!   nothing of what was sent.
//! - A caller may limit what it sends with a [`gate`]: each send asks it at the moment it would
//!   go out.

mod audit;
mod client;
mod decode;
mod error;
mod image;
pub use image::Image;
pub mod gate;
pub mod pace;
mod secret;
#[cfg(test)]
mod tests;

pub use audit::{Audit, AuditRow, AuditSnapshot, Class, Outcome, Traffic};
pub use client::{Client, Connector, Credential, Request, Response, Settings};
pub(crate) use decode::{or_default, tolerant_enum};
pub use error::{Error, ErrorClass};
pub use reqwest::{Method, StatusCode, Url};
pub use secret::Secret;
