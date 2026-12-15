//! Drift: the live apps compared with the desired state, and what octarr does about each
//! difference.
//!
//! [`evaluate`] takes a [`DesiredState`] and a [`LiveState`] that adapters built from the apps,
//! and gives a [`DriftReport`]: one [`Finding`] per difference, each with its [`Remedy`]. Only a
//! [`Remedy::Enforce`] is carried out; a [`Remedy::Recommend`] holds the exact write for a
//! person to make, and a [`Remedy::Escalate`] names what only a person can fix.
//!
//! Where a live value has a shape octarr did not expect (an integer where text was declared),
//! nothing is written: the finding escalates instead, since a write built on a misread value
//! could do harm. A declared value that does not fit what its key accepts is escalated the same
//! way, so a desired state built in code rather than parsed cannot plan a bad write either.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::cause::Cause;
use crate::diagnose::ActionClass;

use super::document::{
	ArrKind, ArrPolicy, DesiredState, Membership, Problem, Scope, Selector, keys,
};
use super::value::{Enforce, Rule, Setting, Value};
use super::vpn::VpnInterface;

/// Settings by normalized key. A key that is absent is not set in the app.
pub type Fields = BTreeMap<String, Value>;

/// What adapters read from the apps in one pass. An app left out was not read, and nothing is
/// judged about it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LiveState {
	/// The request app's defaults, per media manager.
	pub seerr: BTreeMap<ArrKind, Fields>,
	/// Each media manager.
	pub arrs: BTreeMap<ArrKind, ArrLive>,
	/// Jellyfin.
	pub jellyfin: Option<JellyfinLive>,
	/// The download client.
	pub client: Option<ClientLive>,
}

/// One media manager as read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArrLive {
	/// Its settings.
	pub settings: Fields,
	/// Its indexers.
	pub indexers: Vec<IndexerLive>,
	/// Its quality profiles; `None` when they were not read, and then neither membership nor
	/// assertions are judged.
	pub profiles: Option<Vec<ProfileLive>>,
	/// What is assigned a quality profile: series, movies, collections, import lists.
	pub members: Vec<Member>,
	/// Its root folders; `None` when they were not read. Some(empty) means it has none.
	pub root_folders: Option<Vec<String>>,
}

/// One indexer as a media manager has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerLive {
	/// The media manager's id for it.
	pub id: u64,
	/// Its name.
	pub name: String,
	/// Its settings.
	pub settings: Fields,
}

/// One quality profile as read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileLive {
	/// Its name.
	pub name: String,
	/// The qualities it allows.
	pub allowed: BTreeSet<String>,
	/// Its custom-format scores.
	pub scores: BTreeMap<String, i64>,
}

/// What kind of thing is on a quality profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MemberKind {
	/// A series.
	Series,
	/// A movie.
	Movie,
	/// A collection.
	Collection,
	/// An import list.
	ImportList,
}

impl MemberKind {
	/// The name it is shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Series => "series",
			Self::Movie => "movie",
			Self::Collection => "collection",
			Self::ImportList => "import list",
		}
	}
}

/// Something that is assigned a quality profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
	/// What it is.
	pub kind: MemberKind,
	/// The media manager's id for it.
	pub id: u64,
	/// The name of the profile it is on.
	pub profile: String,
}

/// Jellyfin as read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JellyfinLive {
	/// Each library's options, by library name.
	pub libraries: BTreeMap<String, Fields>,
	/// Each user's preferences, by user name.
	pub users: BTreeMap<String, Fields>,
}

/// The download client as read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClientLive {
	/// The interface its session is bound to; `None` or empty when it binds to any.
	pub interface: Option<String>,
	/// Its other preferences.
	pub settings: Fields,
}

/// Where a finding is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Subject {
	/// The request app's defaults for one media manager.
	Seerr(ArrKind),
	/// A media manager.
	Arr(ArrKind),
	/// One of a media manager's indexers.
	Indexer {
		/// The media manager.
		arr: ArrKind,
		/// Its id for the indexer.
		id: u64,
		/// The indexer's name.
		name: String,
	},
	/// One of a media manager's quality profiles.
	Profile {
		/// The media manager.
		arr: ArrKind,
		/// The profile's name.
		name: String,
	},
	/// A series, movie, collection or import list.
	Member {
		/// The media manager.
		arr: ArrKind,
		/// What it is.
		kind: MemberKind,
		/// The media manager's id for it.
		id: u64,
	},
	/// A Jellyfin library.
	Library(String),
	/// A Jellyfin user.
	User(String),
	/// The download client.
	Client,
}

impl fmt::Display for Subject {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Seerr(arr) => write!(f, "seerr ({arr})"),
			Self::Arr(arr) => write!(f, "{arr}"),
			Self::Indexer { arr, id, name } => write!(f, "{arr} indexer {name:?} ({id})"),
			Self::Profile { arr, name } => write!(f, "{arr} profile {name:?}"),
			Self::Member { arr, kind, id } => write!(f, "{arr} {} {id}", kind.as_str()),
			Self::Library(name) => write!(f, "jellyfin library {name:?}"),
			Self::User(name) => write!(f, "jellyfin user {name:?}"),
			Self::Client => f.write_str("download client"),
		}
	}
}

/// A write to an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Write {
	/// Set one setting.
	Set {
		/// Where.
		subject: Subject,
		/// Which setting.
		key: String,
		/// What it becomes.
		value: Value,
	},
	/// Bind the download client's session to a tunnel. The only write that touches the bound
	/// interface, and its target is a [`VpnInterface`], so it can name nothing else.
	BindInterface(VpnInterface),
	/// Move something onto another quality profile.
	MoveToProfile {
		/// The media manager.
		arr: ArrKind,
		/// What it is.
		kind: MemberKind,
		/// Its id.
		id: u64,
		/// The profile it goes to.
		profile: String,
	},
	/// Register octarr's webhook in a media manager.
	RegisterWebhook(ArrKind),
	/// Delete a profile nothing is on.
	DeleteProfile {
		/// The media manager.
		arr: ArrKind,
		/// The profile.
		name: String,
	},
}

/// A write octarr carries out, and how much say the owner has over it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
	/// The owner's say.
	pub class: ActionClass,
	/// The write.
	pub write: Write,
}

/// A custom format a profile scores below its declared minimum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowScore {
	/// The custom format.
	pub format: String,
	/// Its score in the profile; `None` when the profile does not score it.
	pub have: Option<i64>,
	/// The lowest score it may have.
	pub min: i64,
}

/// A profile that lacks what it is declared to have, or is not there at all: the profile
/// definitions were not applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFailure {
	/// The media manager.
	pub arr: ArrKind,
	/// The profile.
	pub profile: String,
	/// Why it fails.
	pub reason: FailureReason,
	/// Qualities it does not allow.
	pub missing_qualities: BTreeSet<String>,
	/// Custom formats scored below their minimum.
	pub low_scores: Vec<LowScore>,
	/// The command that applies the profile definitions again, rendered from the configured
	/// template; `None` when none is configured.
	pub command: Option<String>,
}

/// Why an asserted profile fails its assertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
	/// The media manager has no profile of that name: everything asserted is missing.
	ProfileMissing,
	/// The profile is there and lacks some of what is asserted.
	Lacking,
}

/// What only a person can fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Escalation {
	/// A profile the desired state relies on is not in the app.
	ProfileMissing(String),
	/// A profile lacks what it is declared to have.
	ProfileNotApplied(ProfileFailure),
	/// The declared root folder is not one of the media manager's.
	UnknownRootFolder(String),
	/// What a write would point at could not be checked: the media manager's profiles or root
	/// folders were not read.
	InventoryUnavailable {
		/// The media manager.
		arr: ArrKind,
		/// What was not read.
		what: &'static str,
	},
	/// The live value has a type octarr did not expect, so it writes nothing.
	UnexpectedShape {
		/// What the app holds.
		found: Value,
	},
	/// The declared value does not fit what the key accepts, so it is not written.
	InvalidDeclaration(Problem),
	/// No recycle bin is set and none is declared: replaced files are destroyed.
	NoRecycleBin,
}

impl fmt::Display for Escalation {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::ProfileMissing(name) => write!(f, "profile {name:?} does not exist"),
			Self::ProfileNotApplied(failure) => {
				let state = match failure.reason {
					FailureReason::ProfileMissing => "does not exist",
					FailureReason::Lacking => "lacks what is declared",
				};
				write!(
					f,
					"{} profile {:?} {state}: the profile definitions were not applied",
					failure.arr, failure.profile
				)?;
				if !failure.missing_qualities.is_empty() {
					let names: Vec<_> = failure
						.missing_qualities
						.iter()
						.map(String::as_str)
						.collect();
					write!(f, "; not allowed: {}", names.join(", "))?;
				}
				for low in &failure.low_scores {
					match low.have {
						Some(have) => {
							write!(f, "; {:?} scores {have}, needs {}", low.format, low.min)?;
						}
						None => write!(f, "; {:?} is not scored, needs {}", low.format, low.min)?,
					}
				}
				match &failure.command {
					Some(command) => write!(f, "; run `{command}`"),
					None => f.write_str("; apply the profile definitions again"),
				}
			}
			Self::UnknownRootFolder(folder) => {
				write!(
					f,
					"root folder {folder:?} is not one of the media manager's"
				)
			}
			Self::InventoryUnavailable { arr, what } => {
				write!(
					f,
					"{arr}'s {what} were not read, so the target cannot be checked"
				)
			}
			Self::UnexpectedShape { found } => write!(
				f,
				"the app holds {} ({found}); octarr writes nothing it cannot read",
				found.type_name()
			),
			Self::InvalidDeclaration(problem) => {
				write!(f, "the declared value is refused: {problem}")
			}
			Self::NoRecycleBin => f.write_str(
				"no recycle bin is set, so replaced and deleted files are destroyed; declare one",
			),
		}
	}
}

/// What octarr does about a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remedy {
	/// Carry out the action.
	Enforce(Action),
	/// Report-only: the exact write that would fix it, for a person to make.
	Recommend(Write),
	/// Only a person can fix it.
	Escalate(Escalation),
}

/// One difference between the desired state and an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
	/// The cause it is filed under.
	pub cause: Cause,
	/// Where it is.
	pub subject: Subject,
	/// Which setting or aspect.
	pub key: String,
	/// The live value; `None` when the app has none. Kept so an enforced write can be undone.
	pub before: Option<Value>,
	/// The value the fix sets, when there is one.
	pub after: Option<Value>,
	/// What octarr does about it.
	pub remedy: Remedy,
}

impl Finding {
	/// The before-and-after line for the page and the log, such as
	/// `sonarr › recycle_bin: (unset) → "/srv/trash"`.
	#[must_use]
	pub fn diff(&self) -> String {
		let show =
			|value: Option<&Value>| value.map_or_else(|| "(unset)".to_owned(), Value::to_string);
		match &self.after {
			Some(after) => format!(
				"{} › {}: {} → {}",
				self.subject,
				self.key,
				show(self.before.as_ref()),
				after
			),
			None => format!(
				"{} › {}: {}",
				self.subject,
				self.key,
				show(self.before.as_ref())
			),
		}
	}

	fn escalate(mut self, escalation: Escalation) -> Self {
		self.remedy = Remedy::Escalate(escalation);
		self
	}
}

impl fmt::Display for Finding {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "[{}] {}", self.cause, self.diff())?;
		match &self.remedy {
			Remedy::Enforce(action) => write!(f, " (enforced, {})", action.class),
			Remedy::Recommend(_) => f.write_str(" (report only)"),
			Remedy::Escalate(escalation) => write!(f, " ({escalation})"),
		}
	}
}

/// Every finding of one pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DriftReport {
	/// The findings, in a stable order.
	pub findings: Vec<Finding>,
}

impl DriftReport {
	/// The actions to carry out: the enforced findings' writes.
	pub fn actions(&self) -> impl Iterator<Item = &Action> {
		self.findings
			.iter()
			.filter_map(|finding| match &finding.remedy {
				Remedy::Enforce(action) => Some(action),
				Remedy::Recommend(_) | Remedy::Escalate(_) => None,
			})
	}

	/// Every write the report holds, carried out or recommended.
	pub fn writes(&self) -> impl Iterator<Item = &Write> {
		self.findings
			.iter()
			.filter_map(|finding| match &finding.remedy {
				Remedy::Enforce(action) => Some(&action.write),
				Remedy::Recommend(write) => Some(write),
				Remedy::Escalate(_) => None,
			})
	}
}

/// What the deployment adds to an evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Context {
	/// The command that applies the profile definitions again, such as a restart of the sync
	/// container followed by a sync. `{app}` becomes the media manager and `{profile}` the
	/// profile.
	pub sync_command: Option<String>,
}

impl Context {
	fn sync_command(&self, arr: ArrKind, profile: &str) -> Option<String> {
		self.sync_command.as_ref().map(|template| {
			template
				.replace("{app}", arr.as_str())
				.replace("{profile}", profile)
		})
	}
}

/// Compares the live apps with the desired state.
#[must_use]
pub fn evaluate(desired: &DesiredState, live: &LiveState) -> DriftReport {
	evaluate_with(desired, live, &Context::default())
}

/// Compares the live apps with the desired state, with what the deployment adds.
#[must_use]
pub fn evaluate_with(desired: &DesiredState, live: &LiveState, context: &Context) -> DriftReport {
	let mut findings = Vec::new();

	for arr in ArrKind::ALL {
		let policy = desired.arrs.get(&arr);
		if let Some(fields) = live.seerr.get(&arr) {
			seerr(
				arr,
				desired,
				policy,
				live.arrs.get(&arr),
				fields,
				&mut findings,
			);
		}
		if let Some(arr_live) = live.arrs.get(&arr) {
			arr_drift(arr, policy, arr_live, context, &mut findings);
		}
	}

	if let Some(jellyfin) = &live.jellyfin {
		for (name, fields) in &jellyfin.libraries {
			for (key, setting) in resolve(&desired.libraries, name) {
				let finding = plan(
					Cause::LibraryOptionsDrift,
					Subject::Library(name.clone()),
					Scope::Library,
					key,
					setting,
					fields,
				);
				findings.extend(finding);
			}
		}
		for (name, fields) in &jellyfin.users {
			for (key, setting) in resolve(&desired.users, name) {
				let finding = plan(
					Cause::WrongDefaultAudio,
					Subject::User(name.clone()),
					Scope::User,
					key,
					setting,
					fields,
				);
				findings.extend(finding);
			}
		}
	}

	if let (Some(policy), Some(client)) = (&desired.client, &live.client) {
		if let Some(rule) = policy.interface() {
			interface(rule.want, rule.enforce, client, &mut findings);
		}
		for (key, setting) in policy.settings() {
			let finding = plan(
				Cause::SettingDrift,
				Subject::Client,
				Scope::Client,
				key,
				setting,
				&client.settings,
			);
			findings.extend(finding);
		}
	}

	DriftReport { findings }
}

fn seerr(
	arr: ArrKind,
	desired: &DesiredState,
	policy: Option<&ArrPolicy>,
	arr_live: Option<&ArrLive>,
	fields: &Fields,
	findings: &mut Vec<Finding>,
) {
	let declared = desired.seerr.get(&arr);
	for (key, setting) in declared.into_iter().flatten() {
		let finding = plan(
			Cause::RequestDefaults,
			Subject::Seerr(arr),
			Scope::Seerr,
			key,
			setting,
			fields,
		);
		findings.extend(finding.map(|finding| verify_target(arr, arr_live, finding)));
	}

	// With no declared request default, a default outside the managed set is still wrong:
	// report it, with the media manager's own default as the fix.
	let declares_profile =
		declared.is_some_and(|declared| declared.contains_key(keys::DEFAULT_PROFILE));
	if !declares_profile
		&& let Some(membership) = policy.and_then(|policy| policy.membership.as_ref())
		&& let Some(Value::Text(profile)) = fields.get(keys::DEFAULT_PROFILE)
		&& !membership.managed.contains(profile)
	{
		let after = Value::Text(membership.default.clone());
		let finding = Finding {
			cause: Cause::RequestDefaults,
			subject: Subject::Seerr(arr),
			key: keys::DEFAULT_PROFILE.to_owned(),
			before: Some(Value::Text(profile.clone())),
			after: Some(after.clone()),
			remedy: Remedy::Recommend(Write::Set {
				subject: Subject::Seerr(arr),
				key: keys::DEFAULT_PROFILE.to_owned(),
				value: after,
			}),
		};
		findings.push(verify_target(arr, arr_live, finding));
	}
}

/// A request-default write only stands when the profile or root folder it names is in the media
/// manager; otherwise, or when that could not be read, it escalates.
fn verify_target(arr: ArrKind, arr_live: Option<&ArrLive>, finding: Finding) -> Finding {
	if matches!(finding.remedy, Remedy::Escalate(_)) {
		return finding;
	}
	let Some(Value::Text(target)) = &finding.after else {
		return finding;
	};
	let target = target.clone();
	match finding.key.as_str() {
		keys::DEFAULT_PROFILE => match arr_live.and_then(|live| live.profiles.as_ref()) {
			None => finding.escalate(Escalation::InventoryUnavailable {
				arr,
				what: "quality profiles",
			}),
			Some(profiles) if !profiles.iter().any(|profile| profile.name == target) => {
				finding.escalate(Escalation::ProfileMissing(target))
			}
			Some(_) => finding,
		},
		keys::ROOT_FOLDER => match arr_live.and_then(|live| live.root_folders.as_ref()) {
			None => finding.escalate(Escalation::InventoryUnavailable {
				arr,
				what: "root folders",
			}),
			Some(folders) if !folders.contains(&target) => {
				finding.escalate(Escalation::UnknownRootFolder(target))
			}
			Some(_) => finding,
		},
		_ => finding,
	}
}

fn arr_drift(
	arr: ArrKind,
	policy: Option<&ArrPolicy>,
	live: &ArrLive,
	context: &Context,
	findings: &mut Vec<Finding>,
) {
	let empty = ArrPolicy::default();
	let policy = policy.unwrap_or(&empty);

	for (key, setting) in &policy.settings {
		let cause = match *key {
			keys::PROPERS_AND_REPACKS => Cause::RepackBypass,
			keys::RECYCLE_BIN | keys::RECYCLE_BIN_CLEANUP_DAYS => Cause::PermanentDelete,
			keys::WEBHOOK => Cause::WebhooksSilent,
			_ => Cause::SettingDrift,
		};
		findings.extend(plan(
			cause,
			Subject::Arr(arr),
			Scope::Arr,
			key,
			setting,
			&live.settings,
		));
	}

	// Replaced files are destroyed without a bin, so its absence is reported even undeclared
	if !policy.settings.contains_key(keys::RECYCLE_BIN)
		&& live
			.settings
			.get(keys::RECYCLE_BIN)
			.is_none_or(Value::is_unset)
	{
		findings.push(Finding {
			cause: Cause::PermanentDelete,
			subject: Subject::Arr(arr),
			key: keys::RECYCLE_BIN.to_owned(),
			before: live.settings.get(keys::RECYCLE_BIN).cloned(),
			after: None,
			remedy: Remedy::Escalate(Escalation::NoRecycleBin),
		});
	}

	for indexer in &live.indexers {
		for (key, setting) in &policy.indexer_settings {
			let subject = Subject::Indexer {
				arr,
				id: indexer.id,
				name: indexer.name.clone(),
			};
			let finding = plan(
				Cause::SettingDrift,
				subject,
				Scope::Indexer,
				key,
				setting,
				&indexer.settings,
			);
			findings.extend(finding);
		}
	}

	profile_drift(arr, policy, live, context, findings);
}

/// Membership and assertions: what is on which profile, and what the profiles contain.
fn profile_drift(
	arr: ArrKind,
	policy: &ArrPolicy,
	live: &ArrLive,
	context: &Context,
	findings: &mut Vec<Finding>,
) {
	let Some(live_profiles) = &live.profiles else {
		return;
	};
	let profiles: BTreeMap<&str, &ProfileLive> = live_profiles
		.iter()
		.map(|profile| (profile.name.as_str(), profile))
		.collect();
	let mut missing = BTreeSet::new();

	if let Some(membership) = &policy.membership {
		for name in &membership.managed {
			if !profiles.contains_key(name.as_str()) {
				missing.insert(name.clone());
			}
		}
		members(arr, membership, live, live_profiles, &profiles, findings);
	}

	for assertion in &policy.assertions {
		// A missing profile that is asserted fails its assertion in full, with the same details
		// and the same command as one that lacks part of it
		let profile = profiles.get(assertion.profile.as_str());
		missing.remove(&assertion.profile);
		let reason = if profile.is_some() {
			FailureReason::Lacking
		} else {
			FailureReason::ProfileMissing
		};
		let missing_qualities: BTreeSet<String> = assertion
			.must_allow
			.iter()
			.filter(|quality| profile.is_none_or(|profile| !profile.allowed.contains(*quality)))
			.cloned()
			.collect();
		let low_scores: Vec<LowScore> = assertion
			.min_scores
			.iter()
			.filter_map(|(format, min)| {
				let have = profile.and_then(|profile| profile.scores.get(format).copied());
				have.is_none_or(|have| have < *min).then(|| LowScore {
					format: format.clone(),
					have,
					min: *min,
				})
			})
			.collect();
		if profile.is_none() || !missing_qualities.is_empty() || !low_scores.is_empty() {
			findings.push(Finding {
				cause: Cause::ProfileNotApplied,
				subject: Subject::Profile {
					arr,
					name: assertion.profile.clone(),
				},
				key: "profile_assert".to_owned(),
				before: None,
				after: None,
				remedy: Remedy::Escalate(Escalation::ProfileNotApplied(ProfileFailure {
					arr,
					profile: assertion.profile.clone(),
					reason,
					missing_qualities,
					low_scores,
					command: context.sync_command(arr, &assertion.profile),
				})),
			});
		}
	}

	for name in missing {
		findings.push(Finding {
			cause: Cause::ProfileNotApplied,
			subject: Subject::Profile {
				arr,
				name: name.clone(),
			},
			key: "profile".to_owned(),
			before: None,
			after: None,
			remedy: Remedy::Escalate(Escalation::ProfileMissing(name)),
		});
	}
}

fn members(
	arr: ArrKind,
	membership: &Membership,
	live: &ArrLive,
	live_profiles: &[ProfileLive],
	profiles: &BTreeMap<&str, &ProfileLive>,
	findings: &mut Vec<Finding>,
) {
	let mut in_use = BTreeSet::new();
	for member in &live.members {
		in_use.insert(member.profile.as_str());
		let Some(home) = membership.home_for(&member.profile) else {
			continue;
		};
		// A move onto a profile that is not there would fail; the missing profile is escalated
		if !profiles.contains_key(home) {
			continue;
		}
		let write = Write::MoveToProfile {
			arr,
			kind: member.kind,
			id: member.id,
			profile: home.to_owned(),
		};
		findings.push(Finding {
			cause: Cause::UnmanagedProfile,
			subject: Subject::Member {
				arr,
				kind: member.kind,
				id: member.id,
			},
			key: keys::QUALITY_PROFILE.to_owned(),
			before: Some(Value::Text(member.profile.clone())),
			after: Some(Value::Text(home.to_owned())),
			remedy: Remedy::Enforce(Action {
				class: ActionClass::A1,
				write,
			}),
		});
	}

	// An unmanaged profile nothing is on can go, but deleting is the owner's call
	for profile in live_profiles {
		let name = profile.name.as_str();
		if membership.managed.contains(name) || in_use.contains(name) {
			continue;
		}
		findings.push(Finding {
			cause: Cause::UnmanagedProfile,
			subject: Subject::Profile {
				arr,
				name: name.to_owned(),
			},
			key: "profile".to_owned(),
			before: None,
			after: None,
			remedy: Remedy::Recommend(Write::DeleteProfile {
				arr,
				name: name.to_owned(),
			}),
		});
	}
}

fn interface(want: VpnInterface, enforce: bool, live: &ClientLive, findings: &mut Vec<Finding>) {
	let current = live
		.interface
		.as_deref()
		.filter(|name| !name.trim().is_empty());
	if current == Some(want.as_str()) {
		return;
	}
	let write = Write::BindInterface(want);
	findings.push(Finding {
		cause: Cause::WrongInterface,
		subject: Subject::Client,
		key: keys::NETWORK_INTERFACE.to_owned(),
		before: current.map(|name| Value::Text(name.to_owned())),
		after: Some(Value::Text(want.as_str().to_owned())),
		remedy: if enforce {
			Remedy::Enforce(Action {
				class: ActionClass::A1,
				write,
			})
		} else {
			Remedy::Recommend(write)
		},
	});
}

/// The settings that apply to the library or user `name`: the `"*"` block, with the named block
/// overriding it key by key.
fn resolve<'a>(
	blocks: &'a BTreeMap<Selector, BTreeMap<String, Setting>>,
	name: &str,
) -> BTreeMap<&'a str, &'a Setting> {
	let mut rules = BTreeMap::new();
	for selector in [Selector::All, Selector::Named(name.to_owned())] {
		for (key, setting) in blocks.get(&selector).into_iter().flatten() {
			rules.insert(key.as_str(), setting);
		}
	}
	rules
}

impl Setting {
	/// The value the rule names: the wanted value, or the wanted entries as a list.
	#[must_use]
	pub fn rule_value(&self) -> Value {
		match &self.rule {
			Rule::Equals(value) => value.clone(),
			Rule::Contains(entries) => Value::List(entries.iter().cloned().collect()),
		}
	}
}

/// What a setting should become, given its live value, or `None` when it already complies.
///
/// `Err` holds a live value of a type octarr did not expect.
pub fn target(setting: &Setting, live: Option<&Value>) -> Result<Option<Value>, Value> {
	let live = live.filter(|value| !value.is_unset());
	if setting.enforce == Enforce::IfUnset && live.is_some() {
		return Ok(None);
	}
	match (&setting.rule, live) {
		(Rule::Equals(want), None) => Ok((!want.is_unset()).then(|| want.clone())),
		(Rule::Equals(want), Some(have)) if !want.same_type(have) => Err(have.clone()),
		(Rule::Equals(want), Some(have)) => Ok((!want.same_as(have)).then(|| want.clone())),
		(Rule::Contains(entries), None) => Ok(Some(Value::List(entries.iter().cloned().collect()))),
		(Rule::Contains(entries), Some(Value::List(have))) => {
			let present: BTreeSet<&String> = have.iter().collect();
			let missing: Vec<String> = entries
				.iter()
				.filter(|entry| !present.contains(entry))
				.cloned()
				.collect();
			if missing.is_empty() {
				return Ok(None);
			}
			// Union: what the app has stays as it is, in its order, and the missing entries follow
			let mut union = have.clone();
			union.extend(missing);
			Ok(Some(Value::List(union)))
		}
		(Rule::Contains(_), Some(have)) => Err(have.clone()),
	}
}

/// The finding for one setting, if it drifted.
fn plan(
	cause: Cause,
	subject: Subject,
	scope: Scope,
	key: &str,
	setting: &Setting,
	fields: &Fields,
) -> Option<Finding> {
	// The bound interface is written only through its own rule, to `tun0`, never as a setting
	if keys::is_interface_key(key) {
		return None;
	}
	let before = fields.get(key).cloned();
	let after = match target(setting, before.as_ref()) {
		Ok(Some(after)) => after,
		Ok(None) => return None,
		Err(found) => {
			return Some(Finding {
				cause,
				subject,
				key: key.to_owned(),
				before,
				after: None,
				remedy: Remedy::Escalate(Escalation::UnexpectedShape { found }),
			});
		}
	};

	let kind = scope.kind(key);
	let declared_problem = kind.and_then(|kind| kind.rule_problem(&setting.rule));
	if let Some(problem) = declared_problem {
		return Some(Finding {
			cause,
			subject,
			key: key.to_owned(),
			before,
			after: None,
			remedy: Remedy::Escalate(Escalation::InvalidDeclaration(problem)),
		});
	}

	let write = match (&subject, key) {
		(Subject::Arr(arr), keys::WEBHOOK) => Write::RegisterWebhook(*arr),
		_ => Write::Set {
			subject: subject.clone(),
			key: key.to_owned(),
			value: after.clone(),
		},
	};
	// A key with no schema is never written, whatever the mode says
	let enforced = setting.enforce != Enforce::Report && kind.is_some();
	let remedy = if enforced {
		Remedy::Enforce(Action {
			class: ActionClass::A1,
			write,
		})
	} else {
		Remedy::Recommend(write)
	};
	Some(Finding {
		cause,
		subject,
		key: key.to_owned(),
		before,
		after: Some(after),
		remedy,
	})
}
