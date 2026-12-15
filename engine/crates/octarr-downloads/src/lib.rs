//! The downloads service: every transfer of every download client in one list, read-only.

// What the pages read: the list, the panels, one transfer
pub mod model;
// Asking the clients, only while a page watches or is drawn, and never more than each may be
pub mod poll;
// What a tracker's address and messages may show
mod redact;
// What the engine registers: the routes, the job, the page and the summary for Home
mod service;

pub use self::service::{Downloads, DownloadsStatus, ID, KINDS};
