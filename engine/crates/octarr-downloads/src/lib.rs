//! The downloads service: each client's transfers listed together, and the changes
//! to one transfer at a time that go through the action kernel.

// What may change a transfer, each change through the action kernel
pub mod actions;
// What the pages read: the list, the panels, one transfer
pub mod model;
// Asking the clients, only while a page watches or is drawn, and never more than each may be
pub mod poll;
// What a tracker's address and messages may show
mod redact;
// What the engine registers: the routes, the job, the page and the summary for Home
mod service;
// What a torrent file says about the torrent it adds
mod torrent;

pub use self::service::{Downloads, DownloadsStatus, ID, KINDS};

/// Live transfers used by the content library.
pub mod active;
