//! The desired-state document: its TOML shape, and the validation that turns it into a
//! [`DesiredState`].
//!
//! Parsing happens in two steps. Serde reads the TOML into raw tables that refuse unknown keys;
//! then every setting is checked against what its key accepts, and the rules are checked against
//! each other. Each problem found in the second step is a [`Violation`], and all of them are
//! reported at once. Every error, of either step, carries the dotted path of the key and the line
//! it is on.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;

use serde::Deserialize;
use toml::de::{DeTable, DeValue};

use super::value::{Enforce, Rule, Setting, Value};
use super::vpn::VpnInterface;

/// The normalized names of the settings, shared by the document and the live snapshots that
/// adapters build.
pub mod keys {
	/// Seerr: the server new requests go to.
	pub const DEFAULT_SERVER: &str = "default_server";
	/// Seerr, Sonarr and Radarr: the quality profile new items get.
	pub const DEFAULT_PROFILE: &str = "default_profile";
	/// Seerr: the root folder new requests go to.
	pub const ROOT_FOLDER: &str = "root_folder";
	/// Sonarr and Radarr: whether finished downloads are imported.
	pub const COMPLETED_DOWNLOAD_HANDLING: &str = "completed_download_handling";
	/// Sonarr and Radarr: how propers and repacks are treated.
	pub const PROPERS_AND_REPACKS: &str = "propers_and_repacks";
	/// Sonarr and Radarr, on every indexer: what makes a grabbed download fail.
	pub const INDEXER_FAIL_DOWNLOADS: &str = "indexer_fail_downloads";
	/// Sonarr and Radarr: where replaced and deleted files go instead of being destroyed.
	pub const RECYCLE_BIN: &str = "recycle_bin";
	/// Sonarr and Radarr: how many days the recycle bin keeps a file.
	pub const RECYCLE_BIN_CLEANUP_DAYS: &str = "recycle_bin_cleanup_days";
	/// Sonarr and Radarr: whether octarr's webhook is registered.
	pub const WEBHOOK: &str = "webhook";
	/// Sonarr and Radarr: the profile an item is on.
	pub const QUALITY_PROFILE: &str = "quality_profile";
	/// The download client: the network interface its session is bound to.
	pub const NETWORK_INTERFACE: &str = "current_network_interface";
	/// The download client: how many downloads run at once.
	pub const MAX_ACTIVE_DOWNLOADS: &str = "max_active_downloads";
	/// The download client: whether slow torrents count against the active limit.
	pub const DONT_COUNT_SLOW_TORRENTS: &str = "dont_count_slow_torrents";
	/// The download client: file-name patterns it never downloads.
	pub const EXCLUDED_FILE_NAMES: &str = "excluded_file_names";

	/// Whether `key` binds a session to a network interface or address, under any spelling:
	/// `current_network_interface`, `current_interface_address`, `bindInterface`, …. Such a key is
	/// only ever written through the bound-interface rule, never as an ordinary setting, and its
	/// old value is never offered back.
	#[must_use]
	pub fn is_interface_key(key: &str) -> bool {
		let normal: String = key
			.chars()
			.filter(char::is_ascii_alphanumeric)
			.map(|character| character.to_ascii_lowercase())
			.collect();
		normal.contains("interface") || normal.contains("bindaddress")
	}
}

/// What Sonarr and Radarr accept for how propers and repacks are treated.
pub const PROPERS_AND_REPACKS_VALUES: [&str; 3] =
	["preferAndUpgrade", "doNotUpgrade", "doNotPrefer"];

/// What Sonarr and Radarr accept as reasons an indexer's download fails.
pub const FAIL_DOWNLOAD_VALUES: [&str; 3] = [
	"executables",
	"potentiallyDangerous",
	"userDefinedExtensions",
];

/// What Jellyfin accepts for which embedded subtitles a library uses.
pub const EMBEDDED_SUBTITLE_VALUES: [&str; 4] =
	["AllowAll", "AllowText", "AllowImage", "AllowNone"];

/// What Jellyfin accepts for a user's subtitle mode.
pub const SUBTITLE_MODE_VALUES: [&str; 5] = ["Default", "Always", "OnlyForced", "None", "Smart"];

/// What the coverage default accepts.
pub const COVERAGE_VALUES: [&str; 2] = ["all_aired", "as_requested"];

/// Jellyfin library options octarr may write, each with the only values it accepts. Any other
/// option can only be reported.
const LIBRARY_SCHEMA: [(&str, Kind); 7] = [
	(
		"AllowEmbeddedSubtitles",
		Kind::OneOf(&EMBEDDED_SUBTITLE_VALUES),
	),
	("EnableEmbeddedEpisodeInfos", Kind::Bool),
	("EnableEmbeddedExtrasTitles", Kind::Bool),
	("EnableEmbeddedTitles", Kind::Bool),
	("EnableRealtimeMonitor", Kind::Bool),
	("SaveLocalMetadata", Kind::Bool),
	("SaveSubtitlesWithMedia", Kind::Bool),
];

/// Jellyfin user preferences octarr may write, each with the only values it accepts. Any other
/// preference can only be reported.
const USER_SCHEMA: [(&str, Kind); 6] = [
	("AudioLanguagePreference", Kind::Language),
	("PlayDefaultAudioTrack", Kind::Bool),
	("RememberAudioSelections", Kind::Bool),
	("RememberSubtitleSelections", Kind::Bool),
	("SubtitleLanguagePreference", Kind::Language),
	("SubtitleMode", Kind::OneOf(&SUBTITLE_MODE_VALUES)),
];

/// Jellyfin library options octarr may write. Any other option can only be reported.
pub const LIBRARY_ENFORCEABLE: [&str; 7] = schema_names(&LIBRARY_SCHEMA);

/// Jellyfin user preferences octarr may write. Any other preference can only be reported.
pub const USER_ENFORCEABLE: [&str; 6] = schema_names(&USER_SCHEMA);

const fn schema_names<const N: usize>(schema: &[(&'static str, Kind); N]) -> [&'static str; N] {
	let mut names = [""; N];
	let mut at = 0;
	while at < N {
		names[at] = schema[at].0;
		at += 1;
	}
	names
}

/// The largest active-download limit the document accepts.
const MAX_ACTIVE_LIMIT: i64 = 10_000;

/// The longest recycle-bin retention the document accepts, in days.
const MAX_CLEANUP_DAYS: i64 = 3650;

/// The most enabled indexers the document can ask for.
const MAX_MIN_INDEXERS: i64 = 1000;

/// The media managers whose settings and profiles the document covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArrKind {
	/// Series.
	Sonarr,
	/// Movies.
	Radarr,
}

impl ArrKind {
	/// Both, in the document's order.
	pub const ALL: [Self; 2] = [Self::Sonarr, Self::Radarr];

	/// The name the document uses for it.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Sonarr => "sonarr",
			Self::Radarr => "radarr",
		}
	}
}

impl fmt::Display for ArrKind {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(self.as_str())
	}
}

/// Which Jellyfin libraries or users a block applies to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Selector {
	/// `"*"`: every one. A named block overrides it key by key.
	All,
	/// The one with this name.
	Named(String),
}

impl fmt::Display for Selector {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::All => f.write_str("*"),
			Self::Named(name) => f.write_str(name),
		}
	}
}

/// Which episodes of a series are wanted by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Coverage {
	/// Every episode that has aired.
	AllAired,
	/// Only what was requested.
	AsRequested,
}

impl Coverage {
	/// The name the document uses for it.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::AllAired => "all_aired",
			Self::AsRequested => "as_requested",
		}
	}
}

/// What is declared for Prowlarr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProwlarrPolicy {
	/// The fewest indexers that must be enabled.
	pub min_enabled_indexers: u32,
}

/// A validated desired-state document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesiredState {
	/// The coverage default for series, when declared.
	pub coverage: Option<Coverage>,
	/// The request app's defaults, per media manager it sends requests to.
	pub seerr: BTreeMap<ArrKind, BTreeMap<&'static str, Setting>>,
	/// Each media manager's settings, profiles and assertions.
	pub arrs: BTreeMap<ArrKind, ArrPolicy>,
	/// Jellyfin library options, per library.
	pub libraries: BTreeMap<Selector, BTreeMap<String, Setting>>,
	/// Jellyfin user preferences, per user.
	pub users: BTreeMap<Selector, BTreeMap<String, Setting>>,
	/// The download client's preferences.
	pub client: Option<ClientPolicy>,
	/// Prowlarr, when declared.
	pub prowlarr: Option<ProwlarrPolicy>,
}

/// What is declared for one media manager.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArrPolicy {
	/// The managed profiles, if any are declared.
	pub membership: Option<Membership>,
	/// Settings of the app itself, by key.
	pub settings: BTreeMap<&'static str, Setting>,
	/// Settings every indexer must have, by key.
	pub indexer_settings: BTreeMap<&'static str, Setting>,
	/// What managed profiles must contain.
	pub assertions: Vec<ProfileAssertion>,
}

/// Which quality profiles are managed, and where items on any other profile go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership {
	/// The profiles items may be on.
	pub managed: BTreeSet<String>,
	/// Where an item on any other profile goes, unless a re-homing rule names its profile.
	pub default: String,
	/// Re-homing rules: an unmanaged profile, and the managed profile its items go to.
	pub rehome: BTreeMap<String, String>,
}

impl Membership {
	/// Where an item on `profile` belongs, or `None` when the profile is managed.
	#[must_use]
	pub fn home_for(&self, profile: &str) -> Option<&str> {
		if self.managed.contains(profile) {
			return None;
		}
		Some(self.rehome.get(profile).unwrap_or(&self.default))
	}
}

/// What a profile must contain, checked against the app (the profile definitions themselves come
/// from elsewhere).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileAssertion {
	/// The profile's name.
	pub profile: String,
	/// Qualities the profile must allow.
	pub must_allow: BTreeSet<String>,
	/// Custom formats the profile must score, with the lowest score each may have.
	pub min_scores: BTreeMap<String, i64>,
}

/// The download client's declared preferences.
///
/// Its fields are private: the only ways to make one are the document and
/// [`ClientPolicy::new`], and both refuse an interface key among the ordinary settings, so the
/// bound interface can only come from its [`InterfaceRule`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClientPolicy {
	interface: Option<InterfaceRule>,
	settings: BTreeMap<&'static str, Setting>,
}

impl ClientPolicy {
	/// A policy with these rules, if every setting is an ordinary client preference with a value
	/// it accepts.
	pub fn new(
		interface: Option<InterfaceRule>,
		settings: BTreeMap<&'static str, Setting>,
	) -> Result<Self, Problem> {
		for (key, setting) in &settings {
			let Some(kind) = Scope::Client.kind(key) else {
				return Err(Problem::NotAClientSetting((*key).to_owned()));
			};
			if !kind.admits_rule(&setting.rule) {
				return Err(Problem::WrongType {
					expected: kind.expected(),
					found: setting.rule_value_type(),
				});
			}
		}
		Ok(Self {
			interface,
			settings,
		})
	}

	/// The bound-interface rule.
	#[must_use]
	pub const fn interface(&self) -> Option<&InterfaceRule> {
		self.interface.as_ref()
	}

	/// Every other preference, by key. None of them binds an interface.
	#[must_use]
	pub const fn settings(&self) -> &BTreeMap<&'static str, Setting> {
		&self.settings
	}
}

/// The bound-interface rule.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InterfaceRule {
	/// The tunnel the client must use. A [`VpnInterface`], so no rule can name anything else.
	pub want: VpnInterface,
	/// Whether octarr sets it back (`true`) or only reports (`false`).
	pub enforce: bool,
}

/// Why a document was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesiredError {
	/// It is not valid TOML, or does not have the document's shape.
	Parse(ParseError),
	/// It has the right shape, and these rules are wrong.
	Invalid(Vec<Violation>),
}

impl fmt::Display for DesiredError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Parse(error) => error.fmt(f),
			Self::Invalid(violations) => {
				write!(f, "the desired state has {} problem(s)", violations.len())?;
				for violation in violations {
					write!(f, "; {violation}")?;
				}
				Ok(())
			}
		}
	}
}

impl std::error::Error for DesiredError {}

/// What kind of shape problem a [`ParseError`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseErrorKind {
	/// Not TOML at all.
	Syntax,
	/// A key the document does not have.
	UnknownKey,
	/// A required key is missing.
	MissingKey,
	/// A value of the wrong type.
	WrongType,
}

/// A document that could not be read into the document's shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
	/// What kind of problem it is.
	pub kind: ParseErrorKind,
	/// The dotted path of the key it is at, when the document is TOML at all.
	pub path: Option<String>,
	/// The line it is on, counted from 1, when the parser knows.
	pub line: Option<usize>,
	/// The parser's description.
	pub message: String,
}

impl fmt::Display for ParseError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str("not a valid desired state")?;
		if let Some(line) = self.line {
			write!(f, " at line {line}")?;
		}
		if let Some(path) = &self.path {
			write!(f, " ({path})")?;
		}
		write!(f, ": {}", self.message)
	}
}

/// One rule that is wrong, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
	/// The dotted path of the key, such as `sonarr.recycle_bin`.
	pub path: String,
	/// The line the key, or the nearest table that holds it, is on.
	pub line: Option<usize>,
	/// What is wrong with it.
	pub problem: Problem,
}

impl fmt::Display for Violation {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self.line {
			Some(line) => write!(f, "{} (line {line}): {}", self.path, self.problem),
			None => write!(f, "{}: {}", self.path, self.problem),
		}
	}
}

/// What is wrong with a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
	/// `enforce` is neither a boolean nor `"if_unset"`.
	BadEnforce(String),
	/// Both `want` and `want_contains`.
	WantAndContains,
	/// Neither `want` nor `want_contains`.
	NoWant,
	/// A value of the wrong type for this key.
	WrongType {
		/// What the key takes.
		expected: &'static str,
		/// What it was given.
		found: &'static str,
	},
	/// A number outside what the key takes.
	OutOfRange {
		/// The smallest it takes.
		min: i64,
		/// The largest it takes.
		max: i64,
		/// What it was given.
		found: i64,
	},
	/// A value the key does not take.
	NotOneOf {
		/// What it takes.
		allowed: &'static [&'static str],
		/// What it was given.
		found: String,
	},
	/// A language that is not a three-letter code.
	NotALanguage(String),
	/// An empty value or list where one is needed.
	Empty,
	/// A list entry that is empty or holds control characters.
	BadEntry(String),
	/// A path the key does not take.
	BadPath {
		/// The path given.
		path: String,
		/// Why it is refused.
		reason: &'static str,
	},
	/// An interface that is not the VPN tunnel.
	NotAVpnInterface(String),
	/// A key the client policy does not take as an ordinary setting.
	NotAClientSetting(String),
	/// `want_contains` on a key that is not a list.
	ContainsNotAList,
	/// `want_contains` with `enforce = "if_unset"`: the two disagree on when to write.
	ContainsWithIfUnset,
	/// The bound interface with `enforce = "if_unset"`: a client on the wrong interface would be
	/// left there.
	IfUnsetOnInterface,
	/// The webhook declared as not registered; octarr only ever registers its own.
	WebhookMustBeTrue,
	/// A default profile that is not among the managed profiles.
	DefaultNotManaged(String),
	/// A default profile or re-homing rules with no managed profiles.
	MembershipWithoutManaged,
	/// Managed profiles with no default profile.
	ManagedWithoutDefault,
	/// A re-homing rule whose source is a managed profile.
	RehomeSourceManaged(String),
	/// A re-homing rule whose target is not a managed profile.
	RehomeTargetNotManaged(String),
	/// A request default that the media manager does not manage.
	RequestProfileNotManaged(String),
	/// The same name twice.
	Duplicate(String),
	/// A name that is empty, or a key that is not an option name.
	BadName(String),
	/// `enforce = true` or `"if_unset"` on an option octarr may only report.
	NotEnforceable(String),
}

impl fmt::Display for Problem {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::BadEnforce(found) => {
				write!(
					f,
					"enforce must be true, false or \"if_unset\", not {found:?}"
				)
			}
			Self::WantAndContains => f.write_str("set either want or want_contains, not both"),
			Self::NoWant => f.write_str("set want or want_contains"),
			Self::WrongType { expected, found } => write!(f, "expected {expected}, found {found}"),
			Self::OutOfRange { min, max, found } => {
				write!(f, "{found} is outside {min}..={max}")
			}
			Self::NotOneOf { allowed, found } => {
				write!(f, "{found:?} is not one of {}", allowed.join(", "))
			}
			Self::NotALanguage(found) => {
				write!(
					f,
					"{found:?} is not a three-letter lower-case language code"
				)
			}
			Self::Empty => f.write_str("must not be empty"),
			Self::BadEntry(entry) => {
				write!(f, "entry {entry:?} is empty or holds control characters")
			}
			Self::BadPath { path, reason } => write!(f, "{path:?} {reason}"),
			Self::NotAVpnInterface(name) => write!(
				f,
				"{name:?} is not the VPN tunnel interface; a client can only be bound to `tun0`"
			),
			Self::NotAClientSetting(key) => {
				write!(f, "{key:?} is not an ordinary download-client setting")
			}
			Self::ContainsNotAList => f.write_str("want_contains only applies to a list"),
			Self::ContainsWithIfUnset => {
				f.write_str("want_contains cannot be combined with enforce = \"if_unset\"")
			}
			Self::IfUnsetOnInterface => f.write_str(
				"the bound interface takes enforce = true or false; \"if_unset\" would leave a \
				 client on the wrong interface",
			),
			Self::WebhookMustBeTrue => f.write_str("the webhook can only be declared as true"),
			Self::DefaultNotManaged(name) => {
				write!(f, "default profile {name:?} is not a managed profile")
			}
			Self::MembershipWithoutManaged => {
				f.write_str("default_profile and rehome need managed_profiles")
			}
			Self::ManagedWithoutDefault => f.write_str("managed_profiles need a default_profile"),
			Self::RehomeSourceManaged(name) => {
				write!(f, "{name:?} is managed, so nothing is re-homed from it")
			}
			Self::RehomeTargetNotManaged(name) => {
				write!(f, "re-homing target {name:?} is not a managed profile")
			}
			Self::RequestProfileNotManaged(name) => write!(
				f,
				"request default {name:?} is not among the media manager's managed profiles"
			),
			Self::Duplicate(name) => write!(f, "{name:?} is listed twice"),
			Self::BadName(name) => write!(f, "{name:?} is not a valid name here"),
			Self::NotEnforceable(key) => {
				write!(f, "octarr may only report {key}; use enforce = false")
			}
		}
	}
}

/// Where a setting lives, which decides what its keys accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
	Seerr,
	Arr,
	Indexer,
	Library,
	User,
	Client,
}

impl Scope {
	/// What `key` accepts here; `None` for a key octarr has no schema for, which it may only
	/// report.
	pub(super) fn kind(self, key: &str) -> Option<Kind> {
		let schema: &[(&str, Kind)] = match self {
			Self::Seerr => &[
				(keys::DEFAULT_SERVER, Kind::Text),
				(keys::DEFAULT_PROFILE, Kind::Text),
				(keys::ROOT_FOLDER, Kind::Path),
			],
			Self::Arr => &[
				(keys::COMPLETED_DOWNLOAD_HANDLING, Kind::Bool),
				(
					keys::PROPERS_AND_REPACKS,
					Kind::OneOf(&PROPERS_AND_REPACKS_VALUES),
				),
				(keys::RECYCLE_BIN, Kind::Path),
				(
					keys::RECYCLE_BIN_CLEANUP_DAYS,
					Kind::Int {
						min: 0,
						max: MAX_CLEANUP_DAYS,
					},
				),
				(keys::WEBHOOK, Kind::Bool),
			],
			Self::Indexer => &[(
				keys::INDEXER_FAIL_DOWNLOADS,
				Kind::List(Some(&FAIL_DOWNLOAD_VALUES)),
			)],
			Self::Library => &LIBRARY_SCHEMA,
			Self::User => &USER_SCHEMA,
			Self::Client => &[
				(
					keys::MAX_ACTIVE_DOWNLOADS,
					Kind::Int {
						min: 1,
						max: MAX_ACTIVE_LIMIT,
					},
				),
				(keys::DONT_COUNT_SLOW_TORRENTS, Kind::Bool),
				(keys::EXCLUDED_FILE_NAMES, Kind::List(None)),
			],
		};
		schema
			.iter()
			.find(|(name, _)| *name == key)
			.map(|(_, kind)| *kind)
	}
}

/// What a key accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
	Bool,
	Int {
		min: i64,
		max: i64,
	},
	Text,
	Path,
	OneOf(&'static [&'static str]),
	List(Option<&'static [&'static str]>),
	/// A three-letter lower-case language code, or empty for "none".
	Language,
	/// Any value: app options whose types octarr does not know.
	Any,
}

impl Kind {
	const fn expected(self) -> &'static str {
		match self {
			Self::Bool => "a boolean",
			Self::Int { .. } => "an integer",
			Self::Text | Self::OneOf(_) | Self::Language => "a string",
			Self::Path => "an absolute path",
			Self::List(_) => "a list of strings",
			Self::Any => "a value",
		}
	}

	/// Why `value` does not fit, if it does not.
	fn problem(self, value: &Value) -> Option<Problem> {
		let wrong = || {
			Some(Problem::WrongType {
				expected: self.expected(),
				found: value.type_name(),
			})
		};
		match (self, value) {
			(Self::Any, _) | (Self::Bool, Value::Bool(_)) => None,
			(Self::Int { min, max }, Value::Int(found)) => (!(min..=max).contains(found))
				.then_some(Problem::OutOfRange {
					min,
					max,
					found: *found,
				}),
			(Self::Text, Value::Text(text)) => {
				(!is_name(text)).then(|| Problem::BadName(text.clone()))
			}
			(Self::Path, Value::Text(text)) => path_problem(text).map(|reason| Problem::BadPath {
				path: text.clone(),
				reason,
			}),
			(Self::OneOf(allowed), Value::Text(text)) => {
				(!allowed.contains(&text.as_str())).then(|| Problem::NotOneOf {
					allowed,
					found: text.clone(),
				})
			}
			(Self::Language, Value::Text(text)) => {
				let code = text.len() == 3 && text.bytes().all(|byte| byte.is_ascii_lowercase());
				(!code && !text.is_empty()).then(|| Problem::NotALanguage(text.clone()))
			}
			(Self::List(allowed), Value::List(entries)) => entries
				.iter()
				.find_map(|entry| entry_problem(entry, allowed)),
			_ => wrong(),
		}
	}

	/// Whether every value the rule names fits.
	pub(super) fn admits_rule(self, rule: &Rule) -> bool {
		self.rule_problem(rule).is_none()
	}

	/// Why a value the rule names does not fit, if one does not.
	pub(super) fn rule_problem(self, rule: &Rule) -> Option<Problem> {
		match rule {
			Rule::Equals(value) => self.problem(value),
			Rule::Contains(entries) => match self {
				Self::List(allowed) => entries
					.iter()
					.find_map(|entry| entry_problem(entry, allowed)),
				_ => Some(Problem::ContainsNotAList),
			},
		}
	}
}

fn entry_problem(entry: &str, allowed: Option<&'static [&'static str]>) -> Option<Problem> {
	if entry.trim().is_empty() || entry.chars().any(char::is_control) {
		return Some(Problem::BadEntry(entry.to_owned()));
	}
	allowed
		.filter(|allowed| !allowed.contains(&entry))
		.map(|allowed| Problem::NotOneOf {
			allowed,
			found: entry.to_owned(),
		})
}

impl Setting {
	fn rule_value_type(&self) -> &'static str {
		match &self.rule {
			Rule::Equals(value) => value.type_name(),
			Rule::Contains(_) => "want_contains",
		}
	}
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawDocument {
	coverage: Option<RawCoverage>,
	#[serde(default)]
	seerr: RawSeerr,
	sonarr: Option<RawArr>,
	radarr: Option<RawArr>,
	#[serde(default)]
	jellyfin: RawJellyfin,
	qbittorrent: Option<RawClient>,
	prowlarr: Option<RawProwlarr>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCoverage {
	default: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProwlarr {
	min_enabled_indexers: i64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSeerr {
	sonarr: Option<RawSeerrArr>,
	radarr: Option<RawSeerrArr>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSeerrArr {
	default_server: Option<RawSetting>,
	default_profile: Option<RawSetting>,
	root_folder: Option<RawSetting>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArr {
	managed_profiles: Option<Vec<String>>,
	default_profile: Option<String>,
	#[serde(default)]
	rehome: BTreeMap<String, String>,
	completed_download_handling: Option<RawSetting>,
	propers_and_repacks: Option<RawSetting>,
	indexer_fail_downloads: Option<RawSetting>,
	recycle_bin: Option<RawSetting>,
	recycle_bin_cleanup_days: Option<RawSetting>,
	webhook: Option<RawSetting>,
	#[serde(default)]
	profile_assert: Vec<RawAssert>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAssert {
	profile: String,
	#[serde(default)]
	must_allow: Vec<String>,
	#[serde(default)]
	min_scores: BTreeMap<String, i64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawJellyfin {
	#[serde(default)]
	library: BTreeMap<String, BTreeMap<String, RawSetting>>,
	#[serde(default)]
	user: BTreeMap<String, BTreeMap<String, RawSetting>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClient {
	preferences: RawPreferences,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPreferences {
	current_network_interface: Option<RawSetting>,
	max_active_downloads: Option<RawSetting>,
	dont_count_slow_torrents: Option<RawSetting>,
	excluded_file_names: Option<RawSetting>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSetting {
	want: Option<RawValue>,
	want_contains: Option<Vec<String>>,
	enforce: RawEnforce,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawValue {
	Bool(bool),
	Int(i64),
	Text(String),
	List(Vec<String>),
}

impl From<RawValue> for Value {
	fn from(raw: RawValue) -> Self {
		match raw {
			RawValue::Bool(flag) => Self::Bool(flag),
			RawValue::Int(number) => Self::Int(number),
			RawValue::Text(text) => Self::Text(text),
			RawValue::List(list) => Self::List(list),
		}
	}
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawEnforce {
	Flag(bool),
	Mode(String),
}

impl DesiredState {
	/// Reads and validates a desired-state document.
	///
	/// Unknown keys, values of the wrong type, rules that contradict each other and paths that
	/// are not absolute are refused; nothing in a refused document takes effect.
	pub fn parse(text: &str) -> Result<Self, DesiredError> {
		let spans = Spans::of(text);
		let raw: RawDocument = toml::from_str(text).map_err(|error| {
			let offset = error.span().map(|span| span.start);
			DesiredError::Parse(ParseError {
				kind: classify(error.message()),
				path: offset.and_then(|offset| spans.path_at(offset)),
				line: offset.map(|offset| line_of(text, offset)),
				message: error.message().trim().to_owned(),
			})
		})?;

		let mut check = Checker::default();
		let state = check.document(raw);
		if check.violations.is_empty() {
			Ok(state)
		} else {
			let violations = check
				.violations
				.into_iter()
				.map(|mut violation| {
					violation.line = spans
						.offset_of(&violation.path)
						.map(|offset| line_of(text, offset));
					violation
				})
				.collect();
			Err(DesiredError::Invalid(violations))
		}
	}
}

/// The line `offset` is on, counted from 1.
fn line_of(text: &str, offset: usize) -> usize {
	text.get(..offset)
		.map_or(1, |before| before.matches('\n').count() + 1)
}

/// The dotted path of every key of a document, with where it is written.
struct Spans(Vec<(String, Range<usize>)>);

impl Spans {
	fn of(text: &str) -> Self {
		let mut entries = Vec::new();
		if let Ok(table) = DeTable::parse(text) {
			walk(table.get_ref(), "", &mut entries);
		}
		Self(entries)
	}

	/// The deepest key whose entry holds `offset`.
	fn path_at(&self, offset: usize) -> Option<String> {
		self.0
			.iter()
			.filter(|(_, range)| range.contains(&offset))
			.max_by_key(|(path, _)| path.len())
			.map(|(path, _)| path.clone())
	}

	/// Where the key at `path` is written, or the nearest table above it that is.
	fn offset_of(&self, path: &str) -> Option<usize> {
		self.0
			.iter()
			.filter(|(known, _)| {
				path == known
					|| path
						.strip_prefix(known.as_str())
						.is_some_and(|rest| rest.starts_with(['.', '[']))
			})
			.max_by_key(|(known, _)| known.len())
			.map(|(_, range)| range.start)
	}
}

fn walk(table: &DeTable<'_>, prefix: &str, out: &mut Vec<(String, Range<usize>)>) {
	for (key, value) in table {
		let path = child(prefix, key.get_ref());
		let (key_span, value_span) = (key.span(), value.span());
		let start = key_span.start.min(value_span.start);
		let end = key_span.end.max(value_span.end);
		out.push((path.clone(), start..end));
		inner(value.get_ref(), &path, out);
	}
}

fn inner(value: &DeValue<'_>, path: &str, out: &mut Vec<(String, Range<usize>)>) {
	match value {
		DeValue::Table(table) => walk(table, path, out),
		DeValue::Array(items) => {
			for (at, item) in items.iter().enumerate() {
				let path = format!("{path}[{at}]");
				out.push((path.clone(), item.span()));
				inner(item.get_ref(), &path, out);
			}
		}
		_ => {}
	}
}

/// `prefix.key`, with the key quoted unless it is a bare TOML key.
fn child(prefix: &str, key: &str) -> String {
	let bare = !key.is_empty()
		&& key.chars().all(|character| {
			character.is_ascii_alphanumeric() || character == '_' || character == '-'
		});
	let key = if bare {
		key.to_owned()
	} else {
		format!("{key:?}")
	};
	if prefix.is_empty() {
		key
	} else {
		format!("{prefix}.{key}")
	}
}

/// The dotted path of a key, each segment quoted unless it is a bare TOML key.
fn path(segments: &[&str]) -> String {
	segments
		.iter()
		.fold(String::new(), |prefix, segment| child(&prefix, segment))
}

/// What kind of shape problem a parser message describes. Serde words these messages the same
/// way for every format.
fn classify(message: &str) -> ParseErrorKind {
	if message.contains("unknown field") || message.contains("unknown variant") {
		ParseErrorKind::UnknownKey
	} else if message.contains("missing field") {
		ParseErrorKind::MissingKey
	} else if message.contains("invalid type")
		|| message.contains("invalid value")
		|| message.contains("did not match any variant")
	{
		ParseErrorKind::WrongType
	} else {
		ParseErrorKind::Syntax
	}
}

#[derive(Default)]
struct Checker {
	violations: Vec<Violation>,
}

impl Checker {
	fn fail(&mut self, path: impl Into<String>, problem: Problem) {
		self.violations.push(Violation {
			path: path.into(),
			line: None,
			problem,
		});
	}

	fn document(&mut self, raw: RawDocument) -> DesiredState {
		let mut state = DesiredState {
			coverage: raw.coverage.and_then(|coverage| self.coverage(coverage)),
			prowlarr: raw.prowlarr.and_then(|prowlarr| self.prowlarr(&prowlarr)),
			..DesiredState::default()
		};

		for (kind, arr) in [(ArrKind::Sonarr, raw.sonarr), (ArrKind::Radarr, raw.radarr)] {
			if let Some(arr) = arr {
				state.arrs.insert(kind, self.arr(kind, arr));
			}
		}

		for (kind, seerr) in [
			(ArrKind::Sonarr, raw.seerr.sonarr),
			(ArrKind::Radarr, raw.seerr.radarr),
		] {
			if let Some(seerr) = seerr {
				let membership = state
					.arrs
					.get(&kind)
					.and_then(|arr| arr.membership.as_ref());
				let defaults = self.seerr(kind, seerr, membership);
				state.seerr.insert(kind, defaults);
			}
		}

		state.libraries = self.jellyfin("library", raw.jellyfin.library, Scope::Library);
		state.users = self.jellyfin("user", raw.jellyfin.user, Scope::User);
		state.client = raw
			.qbittorrent
			.map(|client| self.client(client.preferences));
		state
	}

	fn coverage(&mut self, raw: RawCoverage) -> Option<Coverage> {
		match raw.default.as_str() {
			"all_aired" => Some(Coverage::AllAired),
			"as_requested" => Some(Coverage::AsRequested),
			_ => {
				self.fail(
					path(&["coverage", "default"]),
					Problem::NotOneOf {
						allowed: &COVERAGE_VALUES,
						found: raw.default,
					},
				);
				None
			}
		}
	}

	fn prowlarr(&mut self, raw: &RawProwlarr) -> Option<ProwlarrPolicy> {
		let found = raw.min_enabled_indexers;
		match u32::try_from(found) {
			Ok(min) if found <= MAX_MIN_INDEXERS => Some(ProwlarrPolicy {
				min_enabled_indexers: min,
			}),
			_ => {
				self.fail(
					path(&["prowlarr", "min_enabled_indexers"]),
					Problem::OutOfRange {
						min: 0,
						max: MAX_MIN_INDEXERS,
						found,
					},
				);
				None
			}
		}
	}

	fn seerr(
		&mut self,
		kind: ArrKind,
		raw: RawSeerrArr,
		membership: Option<&Membership>,
	) -> BTreeMap<&'static str, Setting> {
		let mut settings = BTreeMap::new();
		let entries = [
			(keys::DEFAULT_SERVER, raw.default_server),
			(keys::DEFAULT_PROFILE, raw.default_profile),
			(keys::ROOT_FOLDER, raw.root_folder),
		];
		for (key, raw) in entries {
			let Some(raw) = raw else { continue };
			let at = path(&["seerr", kind.as_str(), key]);
			let Some(setting) = self.scoped(&at, raw, Scope::Seerr, key) else {
				continue;
			};
			if key == keys::DEFAULT_PROFILE
				&& let (Rule::Equals(Value::Text(profile)), Some(membership)) =
					(&setting.rule, membership)
				&& !membership.managed.contains(profile)
			{
				self.fail(at, Problem::RequestProfileNotManaged(profile.clone()));
				continue;
			}
			settings.insert(key, setting);
		}
		settings
	}

	fn arr(&mut self, kind: ArrKind, raw: RawArr) -> ArrPolicy {
		let prefix = kind.as_str();
		let membership = self.membership(
			prefix,
			raw.managed_profiles,
			raw.default_profile,
			raw.rehome,
		);

		let mut settings = BTreeMap::new();
		let entries = [
			(
				keys::COMPLETED_DOWNLOAD_HANDLING,
				raw.completed_download_handling,
			),
			(keys::PROPERS_AND_REPACKS, raw.propers_and_repacks),
			(keys::RECYCLE_BIN, raw.recycle_bin),
			(keys::RECYCLE_BIN_CLEANUP_DAYS, raw.recycle_bin_cleanup_days),
			(keys::WEBHOOK, raw.webhook),
		];
		for (key, raw) in entries {
			let Some(raw) = raw else { continue };
			let at = path(&[prefix, key]);
			let Some(setting) = self.scoped(&at, raw, Scope::Arr, key) else {
				continue;
			};
			if key == keys::WEBHOOK && setting.rule != Rule::Equals(Value::Bool(true)) {
				self.fail(at, Problem::WebhookMustBeTrue);
				continue;
			}
			settings.insert(key, setting);
		}

		let mut indexer_settings = BTreeMap::new();
		if let Some(raw) = raw.indexer_fail_downloads {
			let key = keys::INDEXER_FAIL_DOWNLOADS;
			if let Some(setting) = self.scoped(&path(&[prefix, key]), raw, Scope::Indexer, key) {
				indexer_settings.insert(key, setting);
			}
		}

		let mut assertions = Vec::new();
		let mut asserted = BTreeSet::new();
		for (at, raw) in raw.profile_assert.into_iter().enumerate() {
			let at = format!("{}[{at}]", path(&[prefix, "profile_assert"]));
			if let Some(assertion) = self.assertion(&at, raw) {
				if asserted.insert(assertion.profile.clone()) {
					assertions.push(assertion);
				} else {
					self.fail(at, Problem::Duplicate(assertion.profile));
				}
			}
		}

		ArrPolicy {
			membership,
			settings,
			indexer_settings,
			assertions,
		}
	}

	fn membership(
		&mut self,
		prefix: &str,
		managed: Option<Vec<String>>,
		default: Option<String>,
		rehome: BTreeMap<String, String>,
	) -> Option<Membership> {
		let managed_path = path(&[prefix, "managed_profiles"]);
		let default_path = path(&[prefix, "default_profile"]);
		let Some(managed_list) = managed.filter(|list| !list.is_empty()) else {
			if default.is_some() || !rehome.is_empty() {
				self.fail(managed_path, Problem::MembershipWithoutManaged);
			}
			return None;
		};

		let mut managed = BTreeSet::new();
		let mut valid = true;
		for name in managed_list {
			if !is_name(&name) {
				self.fail(managed_path.clone(), Problem::BadName(name));
				valid = false;
			} else if !managed.insert(name.clone()) {
				self.fail(managed_path.clone(), Problem::Duplicate(name));
				valid = false;
			}
		}

		let Some(default) = default else {
			self.fail(default_path, Problem::ManagedWithoutDefault);
			return None;
		};
		if !managed.contains(&default) {
			self.fail(default_path, Problem::DefaultNotManaged(default));
			return None;
		}

		for (from, to) in &rehome {
			let at = path(&[prefix, "rehome", from]);
			if !is_name(from) {
				self.fail(at, Problem::BadName(from.clone()));
				valid = false;
			} else if managed.contains(from) {
				self.fail(at, Problem::RehomeSourceManaged(from.clone()));
				valid = false;
			} else if !managed.contains(to) {
				self.fail(at, Problem::RehomeTargetNotManaged(to.clone()));
				valid = false;
			}
		}

		valid.then_some(Membership {
			managed,
			default,
			rehome,
		})
	}

	fn assertion(&mut self, at: &str, raw: RawAssert) -> Option<ProfileAssertion> {
		if !is_name(&raw.profile) {
			self.fail(format!("{at}.profile"), Problem::BadName(raw.profile));
			return None;
		}
		let mut valid = true;
		let mut must_allow = BTreeSet::new();
		for quality in raw.must_allow {
			if !is_name(&quality) {
				self.fail(format!("{at}.must_allow"), Problem::BadEntry(quality));
				valid = false;
			} else if !must_allow.insert(quality.clone()) {
				self.fail(format!("{at}.must_allow"), Problem::Duplicate(quality));
				valid = false;
			}
		}
		for format in raw.min_scores.keys() {
			if !is_name(format) {
				self.fail(format!("{at}.min_scores"), Problem::BadName(format.clone()));
				valid = false;
			}
		}
		if must_allow.is_empty() && raw.min_scores.is_empty() {
			self.fail(at.to_owned(), Problem::Empty);
			valid = false;
		}
		valid.then_some(ProfileAssertion {
			profile: raw.profile,
			must_allow,
			min_scores: raw.min_scores,
		})
	}

	fn jellyfin(
		&mut self,
		scope_name: &str,
		raw: BTreeMap<String, BTreeMap<String, RawSetting>>,
		scope: Scope,
	) -> BTreeMap<Selector, BTreeMap<String, Setting>> {
		let mut blocks = BTreeMap::new();
		for (name, options) in raw {
			let block = path(&["jellyfin", scope_name, &name]);
			let selector = if name == "*" {
				Selector::All
			} else if is_name(&name) {
				Selector::Named(name)
			} else {
				self.fail(block, Problem::BadName(name));
				continue;
			};
			let mut settings = BTreeMap::new();
			for (key, raw) in options {
				let at = child(&block, &key);
				if !is_option_name(&key) {
					self.fail(at, Problem::BadName(key));
					continue;
				}
				let Some(setting) = self.scoped(&at, raw, scope, &key) else {
					continue;
				};
				if setting.enforce != Enforce::Report && scope.kind(&key).is_none() {
					self.fail(at, Problem::NotEnforceable(key));
					continue;
				}
				settings.insert(key, setting);
			}
			blocks.insert(selector, settings);
		}
		blocks
	}

	fn client(&mut self, raw: RawPreferences) -> ClientPolicy {
		let interface = raw
			.current_network_interface
			.and_then(|raw| self.interface(raw));

		let mut settings = BTreeMap::new();
		let entries = [
			(keys::MAX_ACTIVE_DOWNLOADS, raw.max_active_downloads),
			(keys::DONT_COUNT_SLOW_TORRENTS, raw.dont_count_slow_torrents),
			(keys::EXCLUDED_FILE_NAMES, raw.excluded_file_names),
		];
		for (key, raw) in entries {
			let Some(raw) = raw else { continue };
			let at = path(&["qbittorrent", "preferences", key]);
			if let Some(setting) = self.scoped(&at, raw, Scope::Client, key) {
				settings.insert(key, setting);
			}
		}

		ClientPolicy {
			interface,
			settings,
		}
	}

	fn interface(&mut self, raw: RawSetting) -> Option<InterfaceRule> {
		let at = path(&["qbittorrent", "preferences", keys::NETWORK_INTERFACE]);
		// Any value is read here so that every refused name, a blank one included, is reported
		// as what it is: not the VPN interface.
		let setting = self.setting(&at, raw, Kind::Any)?;
		let enforce = match setting.enforce {
			Enforce::Always => true,
			Enforce::Report => false,
			Enforce::IfUnset => {
				self.fail(at, Problem::IfUnsetOnInterface);
				return None;
			}
		};
		let name = match setting.rule {
			Rule::Equals(Value::Text(name)) => name,
			Rule::Equals(other) => {
				self.fail(
					at,
					Problem::WrongType {
						expected: "a string",
						found: other.type_name(),
					},
				);
				return None;
			}
			Rule::Contains(_) => {
				self.fail(at, Problem::ContainsNotAList);
				return None;
			}
		};
		if let Ok(want) = VpnInterface::new(&name) {
			Some(InterfaceRule { want, enforce })
		} else {
			self.fail(at, Problem::NotAVpnInterface(name));
			None
		}
	}

	/// A setting checked against what `key` accepts in `scope`, or against nothing for a key
	/// with no schema.
	fn scoped(&mut self, at: &str, raw: RawSetting, scope: Scope, key: &str) -> Option<Setting> {
		self.setting(at, raw, scope.kind(key).unwrap_or(Kind::Any))
	}

	fn setting(&mut self, at: &str, raw: RawSetting, kind: Kind) -> Option<Setting> {
		let enforce = match raw.enforce {
			RawEnforce::Flag(true) => Enforce::Always,
			RawEnforce::Flag(false) => Enforce::Report,
			RawEnforce::Mode(mode) if mode == "if_unset" => Enforce::IfUnset,
			RawEnforce::Mode(mode) => {
				self.fail(at, Problem::BadEnforce(mode));
				return None;
			}
		};

		let rule = match (raw.want, raw.want_contains) {
			(Some(_), Some(_)) => {
				self.fail(at, Problem::WantAndContains);
				return None;
			}
			(None, None) => {
				self.fail(at, Problem::NoWant);
				return None;
			}
			(Some(want), None) => {
				let value = normalize(Value::from(want), kind);
				if let Some(problem) = kind.problem(&value) {
					self.fail(at, problem);
					return None;
				}
				Rule::Equals(value)
			}
			(None, Some(entries)) => {
				let Kind::List(allowed) = kind else {
					self.fail(at, Problem::ContainsNotAList);
					return None;
				};
				if enforce == Enforce::IfUnset {
					self.fail(at, Problem::ContainsWithIfUnset);
					return None;
				}
				if entries.is_empty() {
					self.fail(at, Problem::Empty);
					return None;
				}
				if let Some(problem) = entries
					.iter()
					.find_map(|entry| entry_problem(entry, allowed))
				{
					self.fail(at, problem);
					return None;
				}
				Rule::Contains(entries.into_iter().collect())
			}
		};
		Some(Setting { rule, enforce })
	}
}

/// A declared list for a list key, deduplicated and sorted: lists are sets to every rule.
fn normalize(value: Value, kind: Kind) -> Value {
	match (kind, value) {
		(Kind::List(_), Value::List(entries)) => Value::List(
			entries
				.into_iter()
				.collect::<BTreeSet<_>>()
				.into_iter()
				.collect(),
		),
		(_, value) => value,
	}
}

/// Whether `name` can name a profile, a quality, a library or a user: not blank, no control
/// characters, no space at either end.
fn is_name(name: &str) -> bool {
	!name.trim().is_empty() && name.trim() == name && !name.chars().any(char::is_control)
}

/// Whether `key` is an app option name: ASCII letters and digits, starting with a letter.
fn is_option_name(key: &str) -> bool {
	let mut chars = key.chars();
	chars
		.next()
		.is_some_and(|first| first.is_ascii_alphabetic())
		&& chars.all(|rest| rest.is_ascii_alphanumeric())
}

/// Why `path` is not a path octarr declares, if it is not.
fn path_problem(path: &str) -> Option<&'static str> {
	if !path.starts_with('/') {
		return Some("is not absolute");
	}
	if path.chars().any(char::is_control) {
		return Some("holds control characters");
	}
	if path == "/" {
		return Some("is the root of the filesystem");
	}
	if path.ends_with('/') {
		return Some("ends with a slash");
	}
	for segment in path.split('/').skip(1) {
		if segment.is_empty() {
			return Some("has an empty segment");
		}
		if segment == "." || segment == ".." {
			return Some("has a `.` or `..` segment");
		}
		if segment.trim() != segment {
			return Some("has a segment with a space at either end");
		}
	}
	None
}
