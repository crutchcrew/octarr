//! Names an incident keeps as `&'static str`, read back from the healer's own table.
//!
//! The names are the code's own literals (a field of the evidence, a playbook), so the set is
//! small and fixed: each distinct one is kept once for the life of the process.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize as _, Deserializer};

/// A kept name. Named apart from `&'static str` so that serde's derive does not take the field
/// for one it borrows from the input.
pub(crate) type Name = &'static str;

static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

/// The kept copy of `name`.
pub(crate) fn intern(name: &str) -> &'static str {
	let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
	if let Some(kept) = names.get(name) {
		return kept;
	}
	let kept: &'static str = Box::leak(name.to_owned().into_boxed_str());
	names.insert(kept);
	kept
}

/// Reads a name with [`intern`].
pub(crate) fn name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Name, D::Error> {
	let name = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;

	Ok(intern(&name))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_name_is_kept_once() {
		let first = intern("series.id");
		let second = intern(&String::from("series.id"));

		assert!(std::ptr::eq(first, second));
	}
}
