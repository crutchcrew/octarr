//! Outside changes: what changed in an app between two passes that octarr did not do.
//!
//! Each pass takes a [`Snapshot`] of the objects worth watching: indexers, quality profiles,
//! release profiles, tags, the download client's preferences and media-management settings. It
//! records, per app and kind of object, whether the read was complete, and per object whether the
//! app returned all of it. [`compare`] sets two snapshots side by side, sets aside what the
//! action ledger says octarr wrote between them, and gives an [`OutsideChange`] for the rest.
//!
//! An outside change keeps two things apart: what is shown (the masked objects and the changed
//! fields) and what could be carried out (the [`Restore`] offer, built only from values that are
//! known in full). Snapshots hold only [`Sanitized`] objects, so neither carries a credential, and
//! no offer ever puts an interface binding back.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

use crate::cause::Cause;
use crate::diagnose::{ActionClass, REDACTED};

use super::document::{DesiredState, keys};
use super::redact::{Node, Sanitized, item_label, list_segment};
use super::value::Enforce;

/// A position in the order of passes and ledger writes: snapshots and writes share one counter
/// that only grows.
pub type Revision = u64;

/// What kind of object a snapshot entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectKind {
	/// An indexer.
	Indexer,
	/// A quality profile.
	QualityProfile,
	/// A release profile.
	ReleaseProfile,
	/// A tag.
	Tag,
	/// The download client's preferences: one object per client.
	ClientPreferences,
	/// Media-management settings: one object per media manager.
	MediaManagement,
}

impl ObjectKind {
	/// The name it is shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Indexer => "indexer",
			Self::QualityProfile => "quality profile",
			Self::ReleaseProfile => "release profile",
			Self::Tag => "tag",
			Self::ClientPreferences => "client preferences",
			Self::MediaManagement => "media management",
		}
	}

	/// Whether objects of this kind can be created and deleted. Settings objects exist once per
	/// app and can only be changed.
	#[must_use]
	pub const fn can_recreate(self) -> bool {
		matches!(
			self,
			Self::Indexer | Self::QualityProfile | Self::ReleaseProfile | Self::Tag
		)
	}
}

/// Which object: the app it is in, its kind and the app's id for it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectKey {
	/// The app's name as configured, such as `sonarr`.
	pub app: String,
	/// What kind of object.
	pub kind: ObjectKind,
	/// The app's id for it; for a singleton such as client preferences, any fixed id.
	pub id: String,
}

impl ObjectKey {
	/// The key of object `id` of `kind` in `app`.
	#[must_use]
	pub fn new(app: impl Into<String>, kind: ObjectKind, id: impl Into<String>) -> Self {
		Self {
			app: app.into(),
			kind,
			id: id.into(),
		}
	}
}

impl fmt::Display for ObjectKey {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{} {} {}", self.app, self.kind.as_str(), self.id)
	}
}

/// How a read of one kind of object in one app went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completeness {
	/// Every object of the kind was read.
	Complete,
	/// Some were read; others may exist.
	Incomplete,
	/// The read failed.
	Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
	object: Sanitized,
	whole: bool,
}

/// The watched objects as one pass read them, masked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
	revision: Revision,
	reads: BTreeMap<(String, ObjectKind), Completeness>,
	objects: BTreeMap<ObjectKey, Entry>,
}

impl Snapshot {
	/// An empty snapshot taken at `revision`.
	#[must_use]
	pub const fn new(revision: Revision) -> Self {
		Self {
			revision,
			reads: BTreeMap::new(),
			objects: BTreeMap::new(),
		}
	}

	/// When it was taken.
	#[must_use]
	pub const fn revision(&self) -> Revision {
		self.revision
	}

	/// Records how the read of `kind` in `app` went. Until it is recorded, a read counts as
	/// incomplete.
	pub fn record_read(&mut self, app: impl Into<String>, kind: ObjectKind, read: Completeness) {
		self.reads.insert((app.into(), kind), read);
	}

	/// How the read of `kind` in `app` went.
	#[must_use]
	pub fn completeness(&self, app: &str, kind: ObjectKind) -> Completeness {
		self.reads
			.get(&(app.to_owned(), kind))
			.copied()
			.unwrap_or(Completeness::Incomplete)
	}

	/// Adds an object the app returned in full, masking its credentials.
	pub fn insert(&mut self, key: ObjectKey, object: Node) {
		self.objects.insert(
			key,
			Entry {
				object: Sanitized::new(object),
				whole: true,
			},
		);
	}

	/// Adds an object the app returned only part of, masking its credentials. It can be shown,
	/// and never recreated.
	pub fn insert_partial(&mut self, key: ObjectKey, object: Node) {
		self.objects.insert(
			key,
			Entry {
				object: Sanitized::new(object),
				whole: false,
			},
		);
	}

	/// The object under `key`.
	#[must_use]
	pub fn get(&self, key: &ObjectKey) -> Option<&Sanitized> {
		self.objects.get(key).map(|entry| &entry.object)
	}

	/// Every object, by key.
	pub fn iter(&self) -> impl Iterator<Item = (&ObjectKey, &Sanitized)> {
		self.objects.iter().map(|(key, entry)| (key, &entry.object))
	}

	/// How many objects it holds.
	#[must_use]
	pub fn len(&self) -> usize {
		self.objects.len()
	}

	/// Whether it holds none.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.objects.is_empty()
	}

	fn is_complete(&self, key: &ObjectKey) -> bool {
		self.completeness(&key.app, key.kind) == Completeness::Complete
	}
}

/// A write octarr made, from the action ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnWrite {
	/// What it wrote to.
	pub key: ObjectKey,
	/// When, in the order snapshots share.
	pub revision: Revision,
	/// Whether the app took it.
	pub outcome: WriteOutcome,
	/// What it did.
	pub change: OwnChange,
}

/// Whether the app took a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
	/// It did.
	Succeeded,
	/// It did not; the write accounts for nothing.
	Failed,
}

/// What octarr did to an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnChange {
	/// Created it.
	Created,
	/// Deleted it.
	Deleted,
	/// Changed these fields.
	Updated(Vec<FieldWrite>),
}

/// One field octarr changed, by its path in the object, as [`FieldChange::path`] spells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldWrite {
	/// Where in the object.
	pub path: String,
	/// What it did there.
	pub op: FieldOp,
}

/// What octarr did to a field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldOp {
	/// Set it to this value.
	Set(Node),
	/// Added these entries to the list it holds, leaving the rest.
	Append(Vec<Node>),
}

/// How an object changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChangeKind {
	/// It appeared.
	Added,
	/// It disappeared.
	Deleted,
	/// Its fields changed.
	Modified,
}

impl ChangeKind {
	/// The word it is shown under.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Added => "added",
			Self::Deleted => "deleted",
			Self::Modified => "modified",
		}
	}
}

/// One field that changed, by its path in the object, such as `fields[name=baseUrl].value`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldChange {
	/// Where in the object.
	pub path: String,
	/// Its value before; `None` when it was not there.
	pub before: Option<Node>,
	/// Its value after; `None` when it is gone.
	pub after: Option<Node>,
}

impl fmt::Display for FieldChange {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let show =
			|node: Option<&Node>| node.map_or_else(|| "(absent)".to_owned(), Node::to_string);
		write!(
			f,
			"{}: {} → {}",
			self.path,
			show(self.before.as_ref()),
			show(self.after.as_ref())
		)
	}
}

/// How octarr offers to put an outside change back. Every offer needs the owner's approval, and
/// holds only values that can be written as they are: never a mask, never an interface binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restore {
	/// Recreate a deleted object.
	Recreate {
		/// The object to create: the last snapshot of it, less its masked fields and any
		/// interface binding.
		payload: Node,
		/// Masked fields a person has to enter again: the app never returned them.
		reenter: Vec<String>,
	},
	/// Set changed fields back to what they were.
	Revert {
		/// Each field and the value it goes back to; `None` removes a field that was added.
		fields: Vec<(String, Option<Node>)>,
		/// Changed fields whose old value was masked, so only a person can put it back.
		reenter: Vec<String>,
		/// Fields where a credential was added or replaced: putting the old value back would
		/// remove it, so that waits for a person to ask for it.
		credential_added: Vec<String>,
	},
	/// Delete an object that appeared.
	Remove,
	/// Nothing can be offered.
	Unavailable(Unavailable),
}

/// Why no restore can be offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
	/// The object exists once per app: it is changed, never created or deleted.
	Singleton,
	/// The app returned only part of the object, so it cannot be recreated from the snapshot.
	PartialRead,
	/// Every changed field is one octarr never puts back, such as an interface binding.
	Withheld,
}

impl Restore {
	/// The owner's say over the offer: it changes an app on request, so it is always asked.
	pub const CLASS: ActionClass = ActionClass::A3;
}

/// A change made outside octarr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutsideChange {
	/// The object.
	pub key: ObjectKey,
	/// How it changed.
	pub kind: ChangeKind,
	/// The object before, masked, for showing; `None` when it was added.
	pub before: Option<Sanitized>,
	/// The object after, masked, for showing; `None` when it was deleted.
	pub after: Option<Sanitized>,
	/// For a modified object, each field that changed that octarr did not change.
	pub fields: Vec<FieldChange>,
	/// Whether to notify at once rather than in the digest: an enabled indexer was deleted or
	/// switched off.
	pub urgent: bool,
	/// The offer to put it back.
	pub restore: Restore,
}

impl OutsideChange {
	/// The cause outside changes are filed under.
	pub const CAUSE: Cause = Cause::OutsideChange;

	/// The changed fields the desired state enforces: those octarr sets back on its own, so the
	/// restore offer only matters for the rest.
	#[must_use]
	pub fn enforced_fields(&self, desired: &DesiredState) -> Vec<&FieldChange> {
		if self.key.kind != ObjectKind::ClientPreferences {
			return Vec::new();
		}
		self.fields
			.iter()
			.filter(|field| client_key_declared(desired, &field.path))
			.collect()
	}
}

impl fmt::Display for OutsideChange {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "{} {}", self.key, self.kind.as_str())?;
		for field in &self.fields {
			write!(f, "; {field}")?;
		}
		Ok(())
	}
}

/// What changed between two snapshots, less what the ledger says octarr wrote between them. The
/// changes come in key order.
///
/// Only successful writes after `before`'s revision and up to `after`'s count: a write at or
/// before the earlier snapshot is already in it. For each field only the latest of them counts,
/// so an older write never accounts for a later change.
///
/// A field an object read only in part leaves out is unknown, not absent: it is never reported as
/// removed or added, and nothing is ever written back to it.
#[must_use]
pub fn compare(before: &Snapshot, after: &Snapshot, ledger: &[OwnWrite]) -> Vec<OutsideChange> {
	let mut writes: Vec<&OwnWrite> = ledger
		.iter()
		.filter(|write| {
			write.outcome == WriteOutcome::Succeeded
				&& before.revision < write.revision
				&& write.revision <= after.revision
		})
		.collect();
	writes.sort_by_key(|write| write.revision);

	let keys: BTreeSet<&ObjectKey> = before.objects.keys().chain(after.objects.keys()).collect();
	let mut changes = Vec::new();

	for key in keys {
		let own: Vec<&OwnWrite> = writes
			.iter()
			.copied()
			.filter(|write| &write.key == key)
			.collect();
		let latest_whole = own.iter().rev().find_map(|write| match write.change {
			OwnChange::Created => Some(ChangeKind::Added),
			OwnChange::Deleted => Some(ChangeKind::Deleted),
			OwnChange::Updated(_) => None,
		});

		match (before.objects.get(key), after.objects.get(key)) {
			(None, None) => {}
			(Some(old), None) => {
				// Missing from a read that was not complete says nothing about it
				if !after.is_complete(key) || latest_whole == Some(ChangeKind::Deleted) {
					continue;
				}
				changes.push(OutsideChange {
					key: key.clone(),
					kind: ChangeKind::Deleted,
					before: Some(old.object.clone()),
					after: None,
					fields: Vec::new(),
					urgent: key.kind == ObjectKind::Indexer && enabled(old.object.node()),
					restore: recreate(key, old),
				});
			}
			(None, Some(new)) => {
				if !before.is_complete(key) || latest_whole == Some(ChangeKind::Added) {
					continue;
				}
				changes.push(OutsideChange {
					key: key.clone(),
					kind: ChangeKind::Added,
					before: None,
					after: Some(new.object.clone()),
					fields: Vec::new(),
					urgent: false,
					restore: if key.kind.can_recreate() {
						Restore::Remove
					} else {
						Restore::Unavailable(Unavailable::Singleton)
					},
				});
			}
			(Some(old), Some(new)) => {
				let mut diffs = Vec::new();
				diff(
					&mut String::new(),
					Some(old.object.node()),
					Some(new.object.node()),
					false,
					&mut diffs,
				);
				// What a partial read left out is unknown, so no change to it is known
				diffs.retain(|diffed| {
					(old.whole || diffed.field.before.is_some())
						&& (new.whole || diffed.field.after.is_some())
				});
				// A list a partial read may have cut short, at any depth of the value, cannot be
				// compared as a whole
				if !old.whole || !new.whole {
					diffs.retain(|diffed| {
						!diffed.field.before.as_ref().is_some_and(holds_list)
							&& !diffed.field.after.as_ref().is_some_and(holds_list)
					});
				}
				diffs.retain(|diffed| !attributed(&diffed.field, &own, new.object.node()));
				if diffs.is_empty() {
					continue;
				}
				let urgent = key.kind == ObjectKind::Indexer
					&& enabled(old.object.node())
					&& !enabled(new.object.node());
				let restore = revert(&diffs);
				let fields = diffs.into_iter().map(|diffed| diffed.field).collect();
				changes.push(OutsideChange {
					key: key.clone(),
					kind: ChangeKind::Modified,
					before: Some(old.object.clone()),
					after: Some(new.object.clone()),
					fields,
					urgent,
					restore,
				});
			}
		}
	}
	changes
}

/// The offer for a deleted object: recreate it, when its kind can be created and the app
/// returned all of it.
fn recreate(key: &ObjectKey, old: &Entry) -> Restore {
	if !key.kind.can_recreate() {
		return Restore::Unavailable(Unavailable::Singleton);
	}
	if !old.whole {
		return Restore::Unavailable(Unavailable::PartialRead);
	}
	let mut reenter = Vec::new();
	let payload =
		executable(old.object.node(), &mut String::new(), &mut reenter).unwrap_or(Node::Null);
	Restore::Recreate { payload, reenter }
}

/// The object with every masked value and interface binding taken out, so it can be written as
/// it is. Each masked value's path goes to `reenter`.
fn executable(node: &Node, path: &mut String, reenter: &mut Vec<String>) -> Option<Node> {
	// A name and value pair that binds an interface goes wherever it sits, like a key that does
	if is_binding_pair(node) {
		return None;
	}
	match node {
		Node::Redacted => {
			reenter.push(path.clone());
			None
		}
		Node::Text(text) if text.contains(REDACTED) => {
			reenter.push(path.clone());
			None
		}
		Node::Map(fields) => {
			let mut kept = BTreeMap::new();
			for (key, value) in fields {
				if keys::is_interface_key(key) {
					continue;
				}
				let length = path.len();
				if !path.is_empty() {
					path.push('.');
				}
				path.push_str(key);
				if let Some(value) = executable(value, path, reenter) {
					kept.insert(key.clone(), value);
				}
				path.truncate(length);
			}
			Some(Node::Map(kept))
		}
		Node::List(items) => {
			let mut kept = Vec::new();
			for (at, item) in items.iter().enumerate() {
				let length = path.len();
				path.push_str(&list_segment(item, at));
				// An item of a name and value list stays, without its masked value
				if let Some(item) = executable(item, path, reenter) {
					kept.push(item);
				}
				path.truncate(length);
			}
			Some(Node::List(kept))
		}
		Node::Null | Node::Bool(_) | Node::Int(_) | Node::Text(_) => Some(node.clone()),
	}
}

/// The name of a name and value pair, such as `{ "name": "bindAddress", "value": … }`.
fn pair_name(item: &Node) -> Option<&str> {
	let Node::Map(fields) = item else {
		return None;
	};
	["name", "key"]
		.iter()
		.find_map(|label| match fields.get(*label) {
			Some(Node::Text(name)) => Some(name.as_str()),
			_ => None,
		})
}

/// Whether a node is a name and value pair that binds an interface.
fn is_binding_pair(node: &Node) -> bool {
	pair_name(node).is_some_and(keys::is_interface_key)
}

/// Whether an interface binding sits anywhere in a value: under a key that names one, or in a
/// name and value pair whose name does, at any depth.
fn binds_interface(node: &Node) -> bool {
	match node {
		Node::Map(fields) => {
			is_binding_pair(node)
				|| fields
					.iter()
					.any(|(key, value)| keys::is_interface_key(key) || binds_interface(value))
		}
		Node::List(items) => items.iter().any(binds_interface),
		Node::Null | Node::Bool(_) | Node::Int(_) | Node::Text(_) | Node::Redacted => false,
	}
}

/// Whether the latest own writes that cover this field account for what it now holds: the latest
/// set, or every append since the latest set or object replacement, taken together. A write
/// inside the field ends the search unattributed.
fn attributed(field: &FieldChange, own: &[&OwnWrite], current: &Node) -> bool {
	let mut appended: Vec<Sanitized> = Vec::new();
	let mut append_path: Option<&str> = None;
	// Paths of the writes already passed over, each later than the one being looked at
	let mut later: Vec<&str> = Vec::new();
	for write in own.iter().rev() {
		let OwnChange::Updated(writes) = &write.change else {
			// The object was created or deleted: nothing written before it counts
			break;
		};
		for written in writes.iter().rev() {
			// A write inside the field changed part of it after, or between, the writes that
			// cover it: those can no longer account for what it holds
			if written.path != field.path && covers(&field.path, &written.path) {
				return false;
			}
			if !covers(&written.path, &field.path) {
				later.push(&written.path);
				continue;
			}
			let changed_since = later
				.iter()
				.any(|path| *path != written.path && covers(&written.path, path));
			later.push(&written.path);
			match &written.op {
				FieldOp::Set(value) => {
					let base = Sanitized::new(value.clone());
					// A mask matching a mask proves nothing about who wrote it
					if contains_mask(base.node()) {
						return false;
					}
					let Some(path) = append_path else {
						return lookup(current, &written.path) == Some(base.node());
					};
					// The list was set, then appended to: it holds both and nothing else
					return path == written.path
						&& !appended.iter().any(|entry| contains_mask(entry.node()))
						&& set_then_appended(lookup(current, path), base.node(), &appended);
				}
				FieldOp::Append(entries) => {
					// A later write inside the list, such as to one slot by position, changed it
					// since: an append matched by entry no longer accounts for anything. A set
					// needs no such check, since it is compared with what the path now holds.
					if changed_since {
						return false;
					}
					// Appends to another list end the run
					if append_path.is_some_and(|path| path != written.path) {
						return appended_accounts(field, append_path, &appended);
					}
					append_path = Some(&written.path);
					appended.extend(entries.iter().cloned().map(Sanitized::new));
				}
			}
		}
	}
	appended_accounts(field, append_path, &appended)
}

/// Whether entries appended at `path` account for the field.
fn appended_accounts(field: &FieldChange, path: Option<&str>, appended: &[Sanitized]) -> bool {
	let Some(path) = path else {
		return false;
	};
	if appended.iter().any(|entry| contains_mask(entry.node())) {
		return false;
	}
	if field.path == path {
		only_appended(field, appended)
	} else {
		// One entry of a list matched by name: it must be new and one octarr added
		field.before.is_none()
			&& field.after.as_ref().is_some_and(|after| {
				!contains_mask(after) && appended.iter().any(|entry| entry.node() == after)
			})
	}
}

/// Whether a list holds exactly what was set and what was appended after, in any order.
fn set_then_appended(current: Option<&Node>, base: &Node, appended: &[Sanitized]) -> bool {
	let (Some(Node::List(have)), Node::List(set)) = (current, base) else {
		return false;
	};
	let mut left: Vec<&Node> = have.iter().collect();
	for item in set.iter().chain(appended.iter().map(Sanitized::node)) {
		let Some(at) = left.iter().position(|candidate| *candidate == item) else {
			return false;
		};
		left.remove(at);
	}
	left.is_empty()
}

/// Whether a whole-list change is exactly the appended entries added, nothing removed and
/// nothing else added.
fn only_appended(field: &FieldChange, expected: &[Sanitized]) -> bool {
	let (Some(Node::List(old)), Some(Node::List(new))) = (&field.before, &field.after) else {
		return false;
	};
	let mut added: Vec<&Node> = new.iter().collect();
	for item in old {
		let Some(at) = added.iter().position(|candidate| *candidate == item) else {
			// Something was removed
			return false;
		};
		added.remove(at);
	}
	let mut wanted: Vec<&Node> = expected.iter().map(Sanitized::node).collect();
	for item in added {
		let Some(at) = wanted.iter().position(|candidate| *candidate == item) else {
			// Something octarr did not add was added
			return false;
		};
		wanted.remove(at);
	}
	true
}

/// Whether a write at `written` covers the field at `path`: the same field, or one inside it.
fn covers(written: &str, path: &str) -> bool {
	path == written
		|| path
			.strip_prefix(written)
			.is_some_and(|rest| rest.starts_with(['.', '[']))
}

/// One step of a field path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
	Key(String),
	Index(usize),
	Label(String, String),
}

fn segments(path: &str) -> Vec<Segment> {
	let mut out = Vec::new();
	let mut rest = path;
	while !rest.is_empty() {
		if let Some(inner) = rest.strip_prefix('[') {
			let close = inner.find(']').unwrap_or(inner.len());
			let token = inner.get(..close).unwrap_or_default();
			out.push(match token.split_once('=') {
				Some((label, value)) => Segment::Label(label.to_owned(), value.to_owned()),
				None => token
					.parse()
					.map_or_else(|_| Segment::Key(token.to_owned()), Segment::Index),
			});
			rest = inner.get(close + 1..).unwrap_or_default();
		} else {
			let rest_trimmed = rest.strip_prefix('.').unwrap_or(rest);
			let end = rest_trimmed.find(['.', '[']).unwrap_or(rest_trimmed.len());
			out.push(Segment::Key(
				rest_trimmed.get(..end).unwrap_or_default().to_owned(),
			));
			rest = rest_trimmed.get(end..).unwrap_or_default();
		}
	}
	out
}

/// The node at `path`.
fn lookup<'a>(node: &'a Node, path: &str) -> Option<&'a Node> {
	segments(path).iter().try_fold(node, step)
}

/// The node one segment down.
fn step<'a>(node: &'a Node, segment: &Segment) -> Option<&'a Node> {
	match (node, segment) {
		(Node::Map(fields), Segment::Key(key)) => fields.get(key),
		(Node::List(items), Segment::Index(at)) => items.get(*at),
		(Node::List(items), Segment::Label(label, value)) => items.iter().find(|item| {
			item_label(item).is_some_and(|(found, text)| found == label && &text == value)
		}),
		_ => None,
	}
}

/// Whether an indexer is enabled in any of the ways the apps spell it.
fn enabled(object: &Node) -> bool {
	let Node::Map(fields) = object else {
		return false;
	};
	[
		"enable",
		"enabled",
		"enableRss",
		"enableAutomaticSearch",
		"enableInteractiveSearch",
	]
	.iter()
	.any(|key| fields.get(*key) == Some(&Node::Bool(true)))
}

fn revert(diffs: &[Diffed]) -> Restore {
	let mut back = Vec::new();
	let mut reenter = Vec::new();
	let mut credential_added = Vec::new();
	let mut withheld = 0;
	for Diffed { field, binding } in diffs {
		// An interface binding is only ever set to the tunnel, never put back, nor carried back
		// inside a parent map or a list of name and value pairs
		if *binding
			|| field.before.as_ref().is_some_and(binds_interface)
			|| field.after.as_ref().is_some_and(binds_interface)
		{
			withheld += 1;
			continue;
		}
		let old_masked = field.before.as_ref().is_some_and(contains_mask);
		let new_masked = field.after.as_ref().is_some_and(contains_mask);
		if old_masked {
			reenter.push(field.path.clone());
		} else if new_masked {
			credential_added.push(field.path.clone());
		} else {
			back.push((field.path.clone(), field.before.clone()));
		}
	}
	if withheld == diffs.len() {
		return Restore::Unavailable(Unavailable::Withheld);
	}
	Restore::Revert {
		fields: back,
		reenter,
		credential_added,
	}
}

/// Whether a value holds a list anywhere in it.
fn holds_list(node: &Node) -> bool {
	match node {
		Node::List(_) => true,
		Node::Map(fields) => fields.values().any(holds_list),
		Node::Null | Node::Bool(_) | Node::Int(_) | Node::Text(_) | Node::Redacted => false,
	}
}

fn contains_mask(node: &Node) -> bool {
	match node {
		Node::Redacted => true,
		Node::List(items) => items.iter().any(contains_mask),
		Node::Map(fields) => fields.values().any(contains_mask),
		Node::Text(text) => text.contains(REDACTED),
		Node::Null | Node::Bool(_) | Node::Int(_) => false,
	}
}

/// A changed field, and whether it sits inside an interface binding: under a key that names one,
/// or inside a name and value pair whose name does, in either snapshot. The flag is carried down
/// the nodes themselves, so no key's punctuation can hide it.
#[derive(Debug)]
struct Diffed {
	field: FieldChange,
	binding: bool,
}

fn diff(
	path: &mut String,
	old: Option<&Node>,
	new: Option<&Node>,
	binding: bool,
	out: &mut Vec<Diffed>,
) {
	if old == new {
		return;
	}
	let binding = binding || old.is_some_and(is_binding_pair) || new.is_some_and(is_binding_pair);
	match (old, new) {
		(Some(Node::Map(old)), Some(Node::Map(new))) => {
			let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
			for key in keys {
				let length = path.len();
				if !path.is_empty() {
					path.push('.');
				}
				path.push_str(key);
				let binding = binding || keys::is_interface_key(key);
				diff(path, old.get(key), new.get(key), binding, out);
				path.truncate(length);
			}
		}
		(Some(Node::List(old)), Some(Node::List(new))) => {
			if let (Some(old_keyed), Some(new_keyed)) = (keyed(old), keyed(new)) {
				let labels: BTreeSet<&String> = old_keyed.keys().chain(new_keyed.keys()).collect();
				for label in labels {
					let old_item = old_keyed.get(label).copied();
					let new_item = new_keyed.get(label).copied();
					let segment = old_item
						.or(new_item)
						.map_or_else(String::new, |item| list_segment(item, 0));
					let length = path.len();
					path.push_str(&segment);
					diff(path, old_item, new_item, binding, out);
					path.truncate(length);
				}
			} else if old.len() == new.len() {
				for (at, (old_item, new_item)) in old.iter().zip(new).enumerate() {
					let length = path.len();
					// Writing to a string does not fail
					let _ = write!(path, "[{at}]");
					diff(path, Some(old_item), Some(new_item), binding, out);
					path.truncate(length);
				}
			} else {
				out.push(Diffed {
					field: FieldChange {
						path: path.clone(),
						before: Some(Node::List(old.clone())),
						after: Some(Node::List(new.clone())),
					},
					binding,
				});
			}
		}
		_ => out.push(Diffed {
			field: FieldChange {
				path: path.clone(),
				before: old.cloned(),
				after: new.cloned(),
			},
			binding,
		}),
	}
}

/// The list's items by their name or id, when every item has a distinct one.
fn keyed(items: &[Node]) -> Option<BTreeMap<String, &Node>> {
	let mut by_label = BTreeMap::new();
	for item in items {
		let (label, value) = item_label(item)?;
		if by_label.insert(format!("{label}={value}"), item).is_some() {
			return None;
		}
	}
	Some(by_label)
}

/// The first segment of a field path: the top-level field it is under.
fn top_level(path: &str) -> &str {
	let end = path.find(['.', '[']).unwrap_or(path.len());
	path.get(..end).unwrap_or(path)
}

/// Whether the desired state enforces the client preference a field path is under.
fn client_key_declared(desired: &DesiredState, path: &str) -> bool {
	let Some(client) = &desired.client else {
		return false;
	};
	let field = top_level(path);
	if keys::is_interface_key(field) {
		return client.interface().is_some_and(|rule| rule.enforce);
	}
	client
		.settings()
		.get(field)
		.is_some_and(|setting| setting.enforce == Enforce::Always)
}
