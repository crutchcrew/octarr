//! Search, the queue and the transfers: the playbooks that grab, release and nudge, each one
//! action at a time through the kernel's permit.

pub mod catalogue;
pub mod detect;
pub mod handlers;
pub mod heal;
pub mod pipeline;
pub mod proposals;
pub mod search;
pub mod world;

#[cfg(test)]
mod tests;
