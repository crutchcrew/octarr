//! The healer's playbooks: what it proposes to the action kernel, what it reads to propose it,
//! and the handlers that carry out what the kernel admits. The reconcilers of
//! [`crate::reconcile`] work beside them.

pub mod followup;
pub mod imports;
pub(crate) mod releases;
pub mod repair;
