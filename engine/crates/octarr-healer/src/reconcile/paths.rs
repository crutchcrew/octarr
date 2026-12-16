//! Field paths into an app's JSON, as the outside-changes comparison spells them:
//! `recycleBin`, `fields[name=baseUrl].value`, `items[3].allowed`.

use serde_json::Value as Json;

/// One step of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
	/// A member of an object.
	Member(String),
	/// The list item whose `label` member is `value`.
	Labelled { label: String, value: String },
	/// The list item at a position.
	At(usize),
}

fn steps(path: &str) -> Option<Vec<Step>> {
	let mut steps = Vec::new();
	for part in path.split('.') {
		let (name, mut rest) = match part.find('[') {
			Some(at) => (&part[..at], &part[at..]),
			None => (part, ""),
		};
		if !name.is_empty() {
			steps.push(Step::Member(name.to_owned()));
		}
		while let Some(open) = rest.strip_prefix('[') {
			let close = open.find(']')?;
			let inside = &open[..close];
			rest = &open[close + 1..];
			match inside.split_once('=') {
				Some((label, value)) => steps.push(Step::Labelled {
					label: label.to_owned(),
					value: value.to_owned(),
				}),
				None => steps.push(Step::At(inside.parse().ok()?)),
			}
		}
		if !rest.is_empty() {
			return None;
		}
	}
	(!steps.is_empty()).then_some(steps)
}

fn matches(item: &Json, label: &str, value: &str) -> bool {
	match item.get(label) {
		Some(Json::String(text)) => text == value,
		Some(Json::Number(number)) => number.to_string() == value,
		_ => false,
	}
}

/// The value at `path` in `json`.
pub(crate) fn get<'a>(json: &'a Json, path: &str) -> Option<&'a Json> {
	let mut at = json;
	for step in steps(path)? {
		at = match step {
			Step::Member(name) => at.get(&name)?,
			Step::Labelled { label, value } => at
				.as_array()?
				.iter()
				.find(|item| matches(item, &label, &value))?,
			Step::At(position) => at.as_array()?.get(position)?,
		};
	}
	Some(at)
}

/// Sets the value at `path` in `json`, or removes it for `None`. Only a member of an object can
/// be added; a list item must already be there. False when the path does not lead anywhere.
pub(crate) fn set(json: &mut Json, path: &str, value: Option<Json>) -> bool {
	let Some(mut steps) = steps(path) else {
		return false;
	};
	let Some(last) = steps.pop() else {
		return false;
	};
	let mut at = json;
	for step in steps {
		let next = match step {
			Step::Member(name) => at.get_mut(&name),
			Step::Labelled { label, value } => at
				.as_array_mut()
				.and_then(|items| items.iter_mut().find(|item| matches(item, &label, &value))),
			Step::At(position) => at.as_array_mut().and_then(|items| items.get_mut(position)),
		};
		let Some(next) = next else {
			return false;
		};
		at = next;
	}
	match (last, value) {
		(Step::Member(name), Some(value)) => at
			.as_object_mut()
			.map(|object| object.insert(name, value))
			.is_some(),
		(Step::Member(name), None) => at
			.as_object_mut()
			.is_some_and(|object| object.remove(&name).is_some()),
		(Step::At(position), Some(value)) => at
			.as_array_mut()
			.and_then(|items| items.get_mut(position))
			.map(|slot| *slot = value)
			.is_some(),
		(Step::Labelled { label, value: name }, Some(value)) => at
			.as_array_mut()
			.and_then(|items| items.iter_mut().find(|item| matches(item, &label, &name)))
			.map(|slot| *slot = value)
			.is_some(),
		(Step::At(_) | Step::Labelled { .. }, None) => false,
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{get, set};

	#[test]
	fn a_path_reaches_members_and_labelled_items() {
		let mut indexer = json!({
			"name": "Example Indexer",
			"fields": [{ "name": "baseUrl", "value": "https://indexer.example" }, { "name": "minimumSeeders", "value": 1 }],
		});

		let changed = set(
			&mut indexer,
			"fields[name=minimumSeeders].value",
			Some(json!(5)),
		);
		let missing = set(&mut indexer, "fields[name=nothing].value", Some(json!(1)));

		assert!(changed);
		assert!(!missing);
		assert_eq!(
			get(&indexer, "fields[name=minimumSeeders].value"),
			Some(&json!(5))
		);
		assert_eq!(get(&indexer, "name"), Some(&json!("Example Indexer")));
	}
}
