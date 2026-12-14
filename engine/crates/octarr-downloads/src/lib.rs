//! The downloads service.

// What the engine registers: the routes, the job, the page and the summary for Home
mod service;

pub use self::service::{Downloads, DownloadsStatus};
