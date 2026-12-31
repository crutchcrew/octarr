//! The healer service.
//!
//! The service itself is what the engine registers: the routes, the job, the page and the summary
//! for Home. The public modules beside it are pure: they read no clock, database or network, and
//! take what they need from the caller.

mod metrics;
mod reconcile;
mod service;
mod store;
mod traffic;

pub mod cause;
pub mod classify;
pub mod desired;
pub mod diagnose;
pub mod explain;
pub mod import;
pub mod media;
pub mod observe;
pub mod outcomes;
pub mod playbooks;
pub mod release;
pub mod search;
pub mod settings;
pub mod sniff;
pub mod state;
pub mod titles;
pub mod web;

pub use self::playbooks::releases::web::{AliasesView, AskAnswer, ReleasesView};
pub use self::reconcile::RUNTIME_JOB;
pub use self::reconcile::web::{ChangesView, ClientsView, DesiredView, RestoreAnswer, RuntimeView};
pub use self::service::{Healer, HealerStatus, RECONCILE_JOB};

/// The content library API.
pub mod content;
