//! The words Sonarr and Radarr use in their own messages.
//!
//! The skeleton of an unknown message keeps a word only if it is on this list: the apps
//! themselves write it, spelled and cased as they write it. Every other word becomes a slot.
//! The list is not a privacy filter. A title can be made of words on it, so a skeleton can
//! still hold words of what the message is about; see [`super::Unknown`] for what follows.
//!
//! The list was taken from the rejection and status messages in the sources of Sonarr 4.0.20,
//! Sonarr 5.0.0 and Radarr 7.0.3. It is sorted, which [`contains`] relies on.

/// Whether the apps write this word, in exactly this spelling.
pub(super) fn contains(word: &str) -> bool {
	WORDS.binary_search(&word).is_ok()
}

/// Whether the word is spelled with a capital only because it opens a sentence: the apps
/// write it in lower case too. "The" and "Episode" are such words; "ID" and "Sonarr" are not.
pub(super) fn is_sentence_case(word: &str) -> bool {
	word.starts_with(|first: char| first.is_ascii_uppercase())
		&& contains(&word.to_ascii_lowercase())
}

#[rustfmt::skip]
const WORDS: [&str; 390] = [
	"AfterRename", "Air", "All", "Ambiguous", "Automatic", "BeforeRename", "Bin", "Blocklisting",
	"Bluray", "CDH", "Caution", "Check", "Checking", "Contains", "Custom", "DHT", "DVD", "Date",
	"Does", "Download", "Ensure", "Episode", "Episodes", "Error", "Existing", "Extras", "FAQ",
	"Failed", "File", "Format", "Formats", "Found", "Free", "Full", "Grab", "Grace", "Group",
	"Hardcode", "Has", "ID", "Import", "Importing", "Indexer", "Invalid", "Language", "Last",
	"Library", "Locked", "Management", "Manual", "Manually", "Mapping", "Media", "Minimum", "Mode",
	"Movie", "Movie's", "Multi-season", "New", "No", "None", "Not", "Older", "One", "Only",
	"Original", "Partial", "Path", "Profile", "Proper", "Quality", "Queued", "Radarr", "Raw",
	"Recent", "Recycling", "Release", "Remote", "Removing", "Repack", "Review", "Runtime", "Sample",
	"Score", "Season", "See", "Series", "Settings", "Single", "Size", "Skipping", "Sonarr", "Space",
	"Split", "TBA", "TVDB", "The", "TheXEM", "This", "Threshold", "Torrent", "Unable", "Unexpected",
	"Unknown", "Upgradable", "Usenet", "Waiting", "Wrong", "You", "a", "above", "absolute",
	"access", "accessible", "adjusted", "administrators", "after", "again", "age", "ago", "air",
	"aired", "alias", "all", "allow", "allowed", "already", "ambiguous", "an", "and", "any", "are",
	"as", "at", "audio", "augment", "automatic", "automatically", "available", "be", "been",
	"before", "being", "below", "better", "big", "blocked", "blocklisted", "but", "by", "cannot",
	"category", "causes", "client", "common", "communicate", "configured", "confirmed",
	"connections", "considered", "considering", "contain", "containing", "contains", "correct",
	"criteria", "cutoff", "dangerous", "date", "days", "defined", "delaying", "deleting", "details",
	"detected", "determine", "did", "different", "disabled", "disk", "do", "does", "doesn't",
	"download", "downloading", "due", "eligible", "enabled", "encrypted", "enough", "entry",
	"episode", "episodes", "equal", "error", "even", "event", "exceed", "executable", "executables",
	"exist", "existing", "exists", "expected", "extension", "extensions", "failed", "failures",
	"file", "filename", "files", "flags", "folder", "for", "found", "free", "from", "grab",
	"grabbed", "greater", "group", "handling", "has", "hash", "have", "haven't", "higher",
	"history", "hours", "identify", "if", "ignore", "ignored", "import", "imported", "improve",
	"in", "increment", "indexer", "individual", "information", "input", "interactive",
	"intermediate", "into", "is", "it", "item", "its", "larger", "later", "least", "link", "local",
	"magnet", "manual", "manually", "mapping", "mappings", "maps", "match", "matched", "matches",
	"matching", "maximum", "may", "meet", "meets", "metadata", "minimum", "minutes", "mismatch",
	"missing", "monitored", "more", "movie", "movies", "multi-part", "multi-season", "multiple",
	"name", "need", "needs", "network", "no", "not", "number", "numbering", "of", "old", "on",
	"one", "only", "or", "pack", "packs", "parse", "path", "pending", "period", "permanently",
	"permissions", "possible", "potentially", "preference", "processing", "profile", "pushed",
	"quality", "queue", "queued", "recently", "rejected", "release", "releases", "repack",
	"reporting", "requested", "required", "resolve", "retention", "revision", "running", "runtime",
	"same", "sample", "scene", "score", "search", "season", "seasons", "seeders", "selected",
	"series", "share", "show", "size", "skipping", "smaller", "space", "split", "stalled",
	"starts", "state", "still", "subs", "support", "supported", "suspected", "tags", "terms",
	"than", "the", "their", "these", "this", "though", "till", "title", "to", "too", "torrent",
	"tracks", "troubleshooting", "try", "unable", "unexpected", "unknown", "unpacked",
	"unsupported", "until", "upgrade", "upgrades", "user", "using", "valid", "validate", "via",
	"video", "wanted", "was", "wasn't", "were", "where", "wiki", "will", "with", "within", "yet",
	"your",
];

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_list_is_sorted_and_free_of_duplicates() {
		let in_order = WORDS.windows(2).all(|pair| pair[0] < pair[1]);

		assert!(in_order);
	}

	#[test]
	fn a_word_counts_only_in_the_spelling_the_apps_use() {
		let cases = [
			("release", true),
			("Release", true),
			("RELEASE", false),
			("wasn't", true),
			("Multi-season", true),
			("example", false),
			("", false),
		];
		for (word, expected) in cases {
			assert_eq!(contains(word), expected, "{word}");
		}
	}

	#[test]
	fn a_capital_that_only_opens_a_sentence_is_told_from_one_that_belongs_to_the_word() {
		let cases = [
			("The", true),
			("Episode", true),
			("Unknown", true),
			("the", false),
			("ID", false),
			("TBA", false),
			("Sonarr", false),
			("Example", false),
		];
		for (word, expected) in cases {
			assert_eq!(is_sentence_case(word), expected, "{word}");
		}
	}
}
