//! Setting values, rules and enforcement modes shared by the document and the drift evaluator.

use std::collections::BTreeSet;
use std::fmt;

/// A setting's value, normalized from whichever app holds it.
///
/// Adapters turn each app's representation into one of these; the evaluator compares them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Value {
	/// A switch.
	Bool(bool),
	/// A whole number.
	Int(i64),
	/// Text: a name, a path, an enum value.
	Text(String),
	/// A list of text entries, such as file-name patterns.
	List(Vec<String>),
}

impl Value {
	/// Whether the value counts as "not set": empty text or an empty list.
	///
	/// A switch that is off or a zero is a choice, not an absence.
	#[must_use]
	pub fn is_unset(&self) -> bool {
		match self {
			Self::Bool(_) | Self::Int(_) => false,
			Self::Text(text) => text.trim().is_empty(),
			Self::List(list) => list.is_empty(),
		}
	}

	/// The name of the value's type, for messages.
	#[must_use]
	pub const fn type_name(&self) -> &'static str {
		match self {
			Self::Bool(_) => "a boolean",
			Self::Int(_) => "an integer",
			Self::Text(_) => "a string",
			Self::List(_) => "a list of strings",
		}
	}

	/// Whether two values say the same thing. Lists compare as sets: the apps keep them in no
	/// meaningful order.
	#[must_use]
	pub fn same_as(&self, other: &Self) -> bool {
		match (self, other) {
			(Self::List(left), Self::List(right)) => {
				left.iter().collect::<BTreeSet<_>>() == right.iter().collect::<BTreeSet<_>>()
			}
			(left, right) => left == right,
		}
	}

	/// Whether both values are of one type.
	#[must_use]
	pub fn same_type(&self, other: &Self) -> bool {
		std::mem::discriminant(self) == std::mem::discriminant(other)
	}
}

impl fmt::Display for Value {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Bool(flag) => write!(f, "{flag}"),
			Self::Int(number) => write!(f, "{number}"),
			Self::Text(text) => write!(f, "{text:?}"),
			Self::List(list) => {
				f.write_str("[")?;
				for (at, entry) in list.iter().enumerate() {
					if at > 0 {
						f.write_str(", ")?;
					}
					write!(f, "{entry:?}")?;
				}
				f.write_str("]")
			}
		}
	}
}

/// What octarr does when a setting differs from what is declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Enforce {
	/// `enforce = true`: correct it, and keep the value from before so it can be undone.
	Always,
	/// `enforce = "if_unset"`: set it only where the app has no value; a value someone chose is
	/// left alone.
	IfUnset,
	/// `enforce = false`: report it with the exact fix, and write nothing.
	Report,
}

impl Enforce {
	/// The mode as the document spells it.
	#[must_use]
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Always => "true",
			Self::IfUnset => "\"if_unset\"",
			Self::Report => "false",
		}
	}
}

/// What a setting must be.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Rule {
	/// `want = …`: exactly this value.
	Equals(Value),
	/// `want_contains = […]`: a list holding at least these entries. Entries someone else added
	/// stay.
	Contains(BTreeSet<String>),
}

/// One declared setting: its rule and how firmly octarr holds to it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Setting {
	/// What the setting must be.
	pub rule: Rule,
	/// What octarr does when it is not.
	pub enforce: Enforce,
}
