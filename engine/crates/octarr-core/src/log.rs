//! The engine's log lines: one line per event, `[engine] ` and a message, with details as
//! `key=value` where they help a grep. Everything goes to stderr, where the web process's own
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
