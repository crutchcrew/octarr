//! The engine's log lines: one line per event, `[engine] ` and a message, with details as
//! `key=value` where they help a grep. A few lines carry a tag of their own ([`tagged`]). Everything goes to stderr, where the web process's own
//! output passes through too, so `docker logs` shows both in the order they happened. There is no
//! access log.
//!
//! A line never carries a secret: the per-boot secret and the metrics token have a type whose
//! debug print is masked ([`crate::config::Secret`]).

use std::fmt::Arguments;
use std::io::Write as _;

fn line(message: Arguments<'_>) {
	// A closed stderr is nothing the engine can report anywhere
	let _ = writeln!(std::io::stderr().lock(), "[engine] {message}");
}

/// A line under a tag of its own instead of `[engine]`, for what an operator greps for by that tag:
/// `[setup]` for the setup code, `[passkeys]` for why a passkey was turned down.
pub fn tagged(tag: &str, message: Arguments<'_>) {
	// A closed stderr is nothing the engine can report anywhere
	let _ = writeln!(std::io::stderr().lock(), "[{tag}] {message}");
}

/// Something an operator may want to know happened: listening, ready, stopped.
pub fn info(message: Arguments<'_>) {
	line(message);
}

/// Something unusual the engine recovered from on its own.
pub fn warn(message: Arguments<'_>) {
	line(message);
}

/// Something failed.
pub fn error(message: Arguments<'_>) {
	line(message);
}
