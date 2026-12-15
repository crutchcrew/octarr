//! Tests of the desired-state module. Every profile, library, user, indexer, path, host and
//! number in them is invented; only the shapes of the settings are real.

mod changes;
mod document;
mod drift;
mod properties;
mod redact;
mod vpn;

use std::collections::{BTreeMap, BTreeSet};

use super::*;

/// A document that uses every section.
const FULL: &str = r#"
coverage = { default = "as_requested" }

[seerr.sonarr]
default_server = { want = "Shows", enforce = true }
default_profile = { want = "Crisp HD", enforce = true }
root_folder = { want = "/srv/library/shows", enforce = true }

[seerr.radarr]
default_profile = { want = "Crisp UHD", enforce = false }

[sonarr]
managed_profiles = ["Crisp HD", "Crisp UHD"]
default_profile = "Crisp HD"
rehome = { "Archive SD" = "Crisp UHD" }
completed_download_handling = { want = false, enforce = false }
propers_and_repacks = { want = "doNotUpgrade", enforce = true }
indexer_fail_downloads = { want_contains = ["potentiallyDangerous", "userDefinedExtensions"], enforce = true }
recycle_bin = { want = "/srv/library/.trash", enforce = false }
recycle_bin_cleanup_days = { want = 21, enforce = false }
webhook = { want = true, enforce = true }

[[sonarr.profile_assert]]
profile = "Crisp HD"
must_allow = ["Bluray-720p", "WEBRip-1080p"]
min_scores = { "Trusted Encoder" = 250 }

[radarr]
managed_profiles = ["Crisp UHD"]
default_profile = "Crisp UHD"
recycle_bin = { want = "/srv/films/.trash", enforce = true }

[jellyfin.library."*"]
EnableEmbeddedExtrasTitles = { want = true, enforce = true }
EnableRealtimeMonitor = { want = true, enforce = true }
AllowEmbeddedSubtitles = { want = "AllowText", enforce = false }

[jellyfin.library."Cartoons"]
EnableEmbeddedExtrasTitles = { want = false, enforce = true }

[jellyfin.user."*"]
SubtitleLanguagePreference = { want = "deu", enforce = "if_unset" }
RememberSubtitleSelections = { want = true, enforce = "if_unset" }

[qbittorrent.preferences]
current_network_interface = { want = "tun0", enforce = true }
max_active_downloads = { want = 3, enforce = true }
dont_count_slow_torrents = { want = false, enforce = true }
excluded_file_names = { want_contains = ["*.bat", "*.cmd", "*.vbs"], enforce = true }

[prowlarr]
min_enabled_indexers = 2
"#;

fn full() -> DesiredState {
	match DesiredState::parse(FULL) {
		Ok(state) => state,
		Err(error) => panic!("the full document is valid: {error}"),
	}
}

fn parse(text: &str) -> DesiredState {
	match DesiredState::parse(text) {
		Ok(state) => state,
		Err(error) => panic!("expected a valid document: {error}"),
	}
}

fn violations(text: &str) -> Vec<Violation> {
	match DesiredState::parse(text) {
		Err(DesiredError::Invalid(violations)) => violations,
		other => panic!("expected violations, got {other:?}"),
	}
}

/// The path and problem of each violation, without the line.
fn problems(text: &str) -> Vec<(String, Problem)> {
	violations(text)
		.into_iter()
		.map(|violation| (violation.path, violation.problem))
		.collect()
}

fn parse_error(text: &str) -> ParseError {
	match DesiredState::parse(text) {
		Err(DesiredError::Parse(error)) => error,
		other => panic!("expected a parse error, got {other:?}"),
	}
}

fn text(value: &str) -> Value {
	Value::Text(value.to_owned())
}

fn list(entries: &[&str]) -> Value {
	Value::List(entries.iter().map(|entry| (*entry).to_owned()).collect())
}

fn fields(entries: &[(&str, Value)]) -> Fields {
	entries
		.iter()
		.map(|(key, value)| ((*key).to_owned(), value.clone()))
		.collect()
}

fn names(entries: &[&str]) -> BTreeSet<String> {
	entries.iter().map(|entry| (*entry).to_owned()).collect()
}

fn map(entries: &[(&str, Node)]) -> Node {
	Node::Map(
		entries
			.iter()
			.map(|(key, value)| ((*key).to_owned(), value.clone()))
			.collect::<BTreeMap<_, _>>(),
	)
}

fn node_text(value: &str) -> Node {
	Node::Text(value.to_owned())
}
