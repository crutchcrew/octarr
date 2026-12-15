//! The head of octarr. Every service and tentacle builds on this crate.
//!
//! - [`actions`]: the action kernel: the ledger, the guards, the decision inbox, and the permit a
//!   write to an app needs.
//! - [`apps`]: the kinds of app, and typed access to the clients built for the configured ones.
//! - [`auth`]: accounts, sessions and passkeys, and the gate every request passes.
//! - [`config`]: the `OCTARR_*` settings, read and checked in one place.
//! - [`db`]: the SQLite database, its migrator and its backup.
//! - [`events`]: the bus that says what changed, and the stream that tells the pages.
//! - [`jobs`]: the periodic jobs and the runner that schedules them.
//! - [`log`]: the engine's log lines.
//! - [`metrics`]: a Prometheus registry any crate registers its series in.
//! - [`net`]: the client's address behind trusted proxies.
//! - [`notify`]: what the owner hears of, now or in the digest, and the one-tap answers.
//! - [`proxy`]: the streaming reverse proxy to the web process.
//! - [`server`]: the public listener, what every response gets on its way out, and the routes the
//!   engine answers itself.
//! - [`service`]: the contract a service implements, and the registry that holds the services.
//! - [`supervisor`]: the web process as a supervised child.

pub mod actions;
pub mod apps;
pub mod auth;
pub mod config;
pub mod db;
pub mod events;
pub mod jobs;
pub mod log;
pub mod metrics;
pub mod net;
pub mod notify;
pub mod proxy;
pub mod server;
pub mod service;
pub mod supervisor;
