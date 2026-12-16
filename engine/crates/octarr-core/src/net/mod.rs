//! What the engine knows about the other end of a connection: the client's address behind trusted
//! proxies, and the scheme the browser used.

pub mod client_addr;

pub use client_addr::{Peer, TrustedProxies, canonical_address, forwarded_proto};
