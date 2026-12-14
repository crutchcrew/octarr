//! The head of octarr. Every service and tentacle builds on this crate.
//!
//! - [`config`]: the `OCTARR_*` settings, read and checked in one place.
//! - [`log`]: the engine's log lines.
//! - [`metrics`]: a Prometheus registry any crate registers its series in.
//! - [`net`]: the client's address behind trusted proxies.
//! - [`proxy`]: the streaming reverse proxy to the web process.
//! - [`server`]: the public listener, what every response gets on its way out, and the routes the
//!   engine answers itself.
//! - [`supervisor`]: the web process as a supervised child.

pub mod config;
pub mod log;
pub mod metrics;
pub mod net;
pub mod proxy;
pub mod server;
pub mod supervisor;
