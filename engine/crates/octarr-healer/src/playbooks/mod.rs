//! The healer's playbooks: what it proposes to the action kernel, and the handlers that carry
//! out what the kernel admits. The reconcilers of [`crate::reconcile`] work beside them.

pub mod m3;
pub mod m4;
pub(crate) mod m5;
