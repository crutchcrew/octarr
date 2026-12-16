//! App objects between JSON and the desired-state module's [`Node`]: read from an app, kept in
//! the database masked, and shown.

use std::collections::BTreeMap;

use serde_json::{Map, Value as Json};

use crate::desired::Node;
use crate::diagnose::REDACTED;

/// An app's JSON as a node. A number that is not whole becomes its text.
pub(crate) fn node_of(json: &Json) -> Node {
	match json {
		Json::Null => Node::Null,
		Json::Bool(flag) => Node::Bool(*flag),
		Json::Number(number) => number
			.as_i64()
			.map_or_else(|| Node::Text(number.to_string()), Node::Int),
		Json::String(text) => Node::Text(text.clone()),
		Json::Array(items) => Node::List(items.iter().map(node_of).collect()),
		Json::Object(fields) => Node::Map(
			fields
				.iter()
				.map(|(key, value)| (key.clone(), node_of(value)))
				.collect(),
		),
	}
}

/// A node as JSON. A masked value is written as the mask's text, so it can never be mistaken
/// for the credential and is read back as masked.
pub(crate) fn json_of(node: &Node) -> Json {
	match node {
		Node::Null => Json::Null,
		Node::Bool(flag) => Json::Bool(*flag),
		Node::Int(number) => Json::from(*number),
		Node::Text(text) => Json::String(text.clone()),
		Node::List(items) => Json::Array(items.iter().map(json_of).collect()),
		Node::Map(fields) => Json::Object(
			fields
				.iter()
				.map(|(key, value)| (key.clone(), json_of(value)))
				.collect::<Map<_, _>>(),
		),
		Node::Redacted => Json::String(REDACTED.to_owned()),
	}
}

/// A node as the database keeps it, read back: the mask's text is masked again.
pub(crate) fn stored_node(json: &Json) -> Node {
	match json {
		Json::String(text) if text == REDACTED => Node::Redacted,
		Json::Array(items) => Node::List(items.iter().map(stored_node).collect()),
		Json::Object(fields) => Node::Map(
			fields
				.iter()
				.map(|(key, value)| (key.clone(), stored_node(value)))
				.collect::<BTreeMap<_, _>>(),
		),
		other => node_of(other),
	}
}
