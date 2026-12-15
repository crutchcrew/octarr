//! The healer service.
//!
//! The service itself is what the engine registers: the routes, the job, the page and the summary
//! for Home. The public modules beside it are pure: they read no clock, database or network, and
//! take what they need from the caller.

mod service;

pub mod cause;
pub mod classify;
pub mod desired;
pub mod diagnose;
pub mod import;
pub mod media;
pub mod outcomes;
pub mod release;
pub mod search;
pub mod sniff;
pub mod state;
pub mod titles;

pub use self::service::{Healer, HealerStatus};
