//! What the healer sees of the pipeline, and the pass that makes sense of it.
//!
//! - [`model`]: the inventory as plain records, independent of any client.
//! - [`read`]: the tentacle reads that fill them, read-only, with every failure noted.
//! - [`carry`]: the last complete read of a source in place of one that failed.
//! - [`correlate`]: every queue row joined to its transfer, or marked a ghost.
//! - [`inspect`]: finished downloads and the storage sentinel, looked at on disk, read-only.
//! - [`pass`]: one reconcile pass over all of it, as pure logic, wiring the item state machine,
//!   the classifier and the cause engine together.
//!
//! What the apps answer when asked is what counts; a webhook only brings the next pass sooner.

pub mod carry;
pub mod correlate;
pub mod inspect;
pub mod model;
pub mod pass;
pub mod read;
