//! The configuration hash: one SHA-256 over the canonical form of a validated desired state.
//!
//! The hash is taken over what the document means, not how it is written: key order, comments,
//! whitespace, the order and duplicates of a set's entries, and inline versus dotted tables do
//! not change it. Any change to a rule does.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

use sha2::{Digest, Sha256};

use super::document::{ArrPolicy, ClientPolicy, DesiredState, Selector};
use super::value::{Rule, Setting, Value};

/// What the canonical form starts with, so a change to the form itself changes every hash.
const FORMAT: &str = "octarr.desired.v1";

/// The SHA-256 of a desired state's canonical form, shown on the Settings page and compared to
/// notice a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConfigHash([u8; 32]);

impl ConfigHash {
	/// The digest's bytes.
	#[must_use]
	pub const fn as_bytes(&self) -> &[u8; 32] {
		&self.0
	}

	/// The first 12 hex digits, for places with little room.
	#[must_use]
	pub fn short(&self) -> String {
		let mut hex = self.to_string();
		hex.truncate(12);
		hex
	}
}

impl fmt::Display for ConfigHash {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		for byte in self.0 {
			write!(f, "{byte:02x}")?;
		}
		Ok(())
	}
}

impl DesiredState {
	/// The hash of what this desired state declares.
	#[must_use]
	pub fn hash(&self) -> ConfigHash {
		let canonical = self.canonical();
		ConfigHash(Sha256::digest(canonical.as_bytes()).into())
	}

	/// The canonical form the hash is taken over: one entry per line, every name and value
	/// length-prefixed, so no two different states share a form.
	#[must_use]
	pub fn canonical(&self) -> String {
		let mut out = Canon(String::new());
		out.line(&[FORMAT], "");
		if let Some(coverage) = self.coverage {
			out.line(&["coverage", "default"], coverage.as_str());
		}
		if let Some(prowlarr) = self.prowlarr {
			out.line(
				&["prowlarr", "min_enabled_indexers"],
				&prowlarr.min_enabled_indexers.to_string(),
			);
		}

		for (arr, settings) in &self.seerr {
			out.settings(&["seerr", arr.as_str()], settings);
		}
		for (arr, policy) in &self.arrs {
			out.arr(arr.as_str(), policy);
		}
		for (scope, blocks) in [("library", &self.libraries), ("user", &self.users)] {
			for (selector, settings) in blocks {
				let selector = match selector {
					Selector::All => "*".to_owned(),
					Selector::Named(name) => format!("={name}"),
				};
				out.settings(&["jellyfin", scope, &selector], settings);
			}
		}
		if let Some(client) = &self.client {
			out.client(client);
		}
		out.0
	}
}

struct Canon(String);

impl Canon {
	fn line(&mut self, path: &[&str], value: &str) {
		for segment in path {
			self.token(segment);
		}
		self.0.push('=');
		self.token(value);
		self.0.push('\n');
	}

	fn token(&mut self, text: &str) {
		// Writing to a string does not fail
		let _ = write!(self.0, "{}:{text};", text.len());
	}

	fn settings<K: AsRef<str>>(&mut self, path: &[&str], settings: &BTreeMap<K, Setting>) {
		for (key, setting) in settings {
			let mut full = path.to_vec();
			full.push(key.as_ref());
			self.line(&full, &encode(setting));
		}
	}

	fn arr(&mut self, arr: &str, policy: &ArrPolicy) {
		if let Some(membership) = &policy.membership {
			self.line(&[arr, "managed"], &list(&membership.managed));
			self.line(&[arr, "default"], &membership.default);
			for (from, to) in &membership.rehome {
				self.line(&[arr, "rehome", from], to);
			}
		}
		self.settings(&[arr, "setting"], &policy.settings);
		self.settings(&[arr, "indexer"], &policy.indexer_settings);

		let mut assertions: Vec<_> = policy.assertions.iter().collect();
		assertions.sort_by(|left, right| left.profile.cmp(&right.profile));
		for assertion in assertions {
			let profile = assertion.profile.as_str();
			self.line(
				&[arr, "assert", profile, "allow"],
				&list(&assertion.must_allow),
			);
			for (format, score) in &assertion.min_scores {
				self.line(
					&[arr, "assert", profile, "score", format],
					&score.to_string(),
				);
			}
		}
	}

	fn client(&mut self, client: &ClientPolicy) {
		if let Some(interface) = client.interface() {
			let enforce = if interface.enforce { "true" } else { "false" };
			self.line(
				&["client", "interface"],
				&format!("{}|{enforce}", interface.want),
			);
		}
		self.settings(&["client"], client.settings());
	}
}

fn encode(setting: &Setting) -> String {
	let rule = match &setting.rule {
		Rule::Equals(value) => format!("eq:{}", value_token(value)),
		Rule::Contains(entries) => format!("contains:{}", list(entries)),
	};
	format!("{rule}|{}", setting.enforce.as_str())
}

fn value_token(value: &Value) -> String {
	match value {
		Value::Bool(flag) => format!("b:{flag}"),
		Value::Int(number) => format!("i:{number}"),
		Value::Text(text) => format!("s:{}:{text}", text.len()),
		// Lists are sets to every rule, so their canonical form is sorted and deduplicated
		Value::List(entries) => format!("l:{}", list(&entries.iter().collect::<BTreeSet<_>>())),
	}
}

fn list<T: AsRef<str>>(entries: &BTreeSet<T>) -> String {
	let mut out = format!("{}[", entries.len());
	for entry in entries {
		let entry = entry.as_ref();
		// Writing to a string does not fail
		let _ = write!(out, "{}:{entry};", entry.len());
	}
	out.push(']');
	out
}
