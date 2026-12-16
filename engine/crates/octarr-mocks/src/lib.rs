//! Mock apps for octarr's tests.
//!
//! Each mock is an in-process HTTP server on a loopback port that answers like the app it stands
//! for, as far as the tentacles use it:
//!
//! - [`sonarr`] and [`qbittorrent`] each have a state to serve, built in code or read from JSON,
//!   and a `start` function that returns a handle.
//! - [`transmission`] has the same, and answers with the session id a Transmission daemon asks for.
//! - Every handle is a [`Mock`]: it keeps a log of the requests it got, so a test can prove that no
//!   write was sent, and it takes a [`Fault`] per route.
//! - The `octarr-mock` binary serves the same mocks from a JSON file, for end-to-end tests.
//!
//! Every title, hash and address in the fixtures is invented.
//!
//! A mock answers each request on a connection of its own (`connection: close`), so a fault that
//! is injected between two requests always meets the next one.

// The fixtures write whole API records as `json!` literals, and one literal of sixty fields goes
// past the default macro recursion limit
#![recursion_limit = "256"]

mod arr;
pub mod jellyfin;
mod metainfo;
pub mod prowlarr;
pub mod qbittorrent;
pub mod radarr;
pub mod seerr;
mod server;
pub mod sonarr;
pub mod transmission;

pub mod bazarr;
pub mod flaresolverr;
pub mod gluetun;
pub mod ntfy;

pub use server::{Fault, Mock, Recorded};
