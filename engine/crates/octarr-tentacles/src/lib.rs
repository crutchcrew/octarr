//! The tentacles: one typed client per app octarr reaches into.
//!
//! Every tentacle has the same shape, and [`sonarr`] is the one to copy:
//!
//! - [`http`]: one [`http::Client`] per tentacle over a shared [`http::Connector`]. Every call takes
//!   its deadline from the caller, every failure is one [`http::Error`], and a request is a read, a
//!   write or a notification. A write needs a `WritePermit` from `octarr_core::actions`. A
//!   notification is what a channel such as [`ntfy`] is handed: it changes nothing in the media
//!   stack, needs no permit and is counted apart.
//! - [`breaker`]: stops calling an app that keeps failing, and at once when it refuses the
//!   credential.
//! - [`cache`]: keyed, single-flight, with change notifications and a poller that runs only while
//!   someone subscribes.
//! - [`contract`]: checks the app's version against what the tentacle was written for.
//! - [`health`]: the [`health::Tentacle`] trait and the snapshot the Apps page lists.
//!
//! Download clients also implement [`download::DownloadClient`], and [`qbittorrent`] is the first
//! to do it. The services are written against that trait, never against one client.
//! [`transmission`] is the second, behind the same trait and the same conformance suite.
//!
//! A tentacle reads no environment variable and keeps no metrics registry: it takes its connection
//! settings as parameters and exposes snapshots.

mod arr;
pub mod breaker;
pub mod cache;
pub mod contract;
pub mod download;
pub mod health;
pub mod http;
pub mod jellyfin;
mod kinds;
pub mod paging;
pub mod prowlarr;
pub mod qbittorrent;
pub mod radarr;
pub mod seerr;
pub mod settings_write;
pub mod sonarr;
mod sync;
pub mod time;
pub mod transmission;

pub mod bazarr;
pub mod flaresolverr;
pub mod gluetun;
pub mod ntfy;

use std::future::Future;
use std::pin::Pin;

/// The clock every tentacle uses. It is tokio's, so tests run on its paused time.
pub use tokio::time::Instant;

/// A boxed future, so the tentacle traits can be used as `dyn` objects.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
