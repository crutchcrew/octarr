//! What the remote commands print without `--json`: a few lines or a table per answer, read from
//! the API's JSON. Every text an answer carries is shown cleaned ([`clean`]): an app names a
//! title, and a title can hold what a terminal would take as a command.

use std::fmt::Write as _;

use serde_json::Value;

/// The longest text of an answer shown in a table's cell, in characters.
const CELL: usize = 60;

/// The longest text of an answer shown on a line of its own, in characters.
const LINE: usize = 200;

/// `text` without control characters or the marks that reorder what follows them, a line break
/// or a tab made a space.
#[must_use]
pub fn kept(text: &str) -> String {
	text.chars()
		.map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
		.filter(|c| {
			!c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
		})
		.collect()
}

/// `text` [`kept`], and at most `max` characters long.
#[must_use]
pub fn clean(text: &str, max: usize) -> String {
	let kept = kept(text);

	if kept.chars().count() > max {
		let mut cut: String = kept.chars().take(max.saturating_sub(1)).collect();
		cut.push('…');
		cut
	} else {
		kept
	}
}

/// The text at `key`, cleaned to `max`, or an empty string.
fn text_of(value: &Value, key: &str, max: usize) -> String {
	match value.get(key) {
		Some(Value::String(text)) => clean(text, max),
		Some(Value::Number(number)) => number.to_string(),
		Some(Value::Bool(flag)) => flag.to_string(),
		_ => String::new(),
	}
}

fn cell(value: &Value, key: &str) -> String {
	text_of(value, key, CELL)
}

fn line(value: &Value, key: &str) -> String {
	text_of(value, key, LINE)
}

fn number(value: &Value, key: &str) -> i64 {
	value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
	value
		.get(key)
		.and_then(Value::as_array)
		.map_or(&[], Vec::as_slice)
}

/// The names of a list of strings, joined.
fn names(value: &Value, key: &str) -> String {
	array(value, key)
		.iter()
		.filter_map(Value::as_str)
		.map(|name| clean(name, CELL))
		.collect::<Vec<_>>()
		.join(", ")
}

/// An action class as the pages write it: `A0`…`A3`, `ESC`.
fn class(value: &Value) -> String {
	cell(value, "class").to_uppercase()
}

/// How long ago `at` was, from `now`, both in Unix milliseconds; or how long until it.
#[must_use]
pub fn age(now: i64, at: i64) -> String {
	let (span, later) = if at > now {
		(at - now, true)
	} else {
		(now - at, false)
	};
	let seconds = span / 1000;
	let amount = match seconds {
		0..60 => return "just now".to_owned(),
		60..3600 => format!("{}m", seconds / 60),
		3600..86_400 => format!("{}h", seconds / 3600),
		_ => format!("{}d", seconds / 86_400),
	};

	if later {
		format!("in {amount}")
	} else {
		format!("{amount} ago")
	}
}

/// The age of the time at `key`, or `-` when there is none.
fn age_of(value: &Value, key: &str, now: i64) -> String {
	value
		.get(key)
		.and_then(Value::as_i64)
		.map_or_else(|| "-".to_owned(), |at| age(now, at))
}

/// A size in bytes, in binary units.
#[must_use]
pub fn bytes(size: u64) -> String {
	const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];

	if size < 1024 {
		return format!("{size} B");
	}

	#[expect(
		clippy::cast_precision_loss,
		reason = "a size shown to one decimal needs no more than f64 keeps"
	)]
	let mut shown = size as f64 / 1024.0;
	let mut unit = 0;

	while shown >= 1024.0 && unit < UNITS.len() - 1 {
		shown /= 1024.0;
		unit += 1;
	}

	format!("{shown:.1} {}", UNITS[unit])
}

/// Rows under a header, each column as wide as its widest cell. The last column is not padded.
#[must_use]
pub fn table(header: &[&str], rows: &[Vec<String>]) -> String {
	let mut widths: Vec<usize> = header.iter().map(|title| title.chars().count()).collect();

	for row in rows {
		for (width, cell) in widths.iter_mut().zip(row) {
			*width = (*width).max(cell.chars().count());
		}
	}

	let mut out = String::new();
	let header: Vec<String> = header.iter().map(|title| (*title).to_owned()).collect();

	for row in std::iter::once(&header).chain(rows) {
		let last = row.len().saturating_sub(1);
		let mut written = String::new();

		for (index, (cell, width)) in row.iter().zip(&widths).enumerate() {
			if index == last {
				written.push_str(cell);
			} else {
				let _ = write!(written, "{cell:<width$}  ");
			}
		}

		out.push_str(written.trim_end());
		out.push('\n');
	}

	out
}

/// `octarr status`: Home's answer, and the healer's overview or why there is none.
#[must_use]
pub fn status(home: &Value, healer: Result<&Value, String>, now: i64) -> String {
	let mut out = String::new();
	let apps = home.get("apps").unwrap_or(&Value::Null);
	let _ = write!(
		out,
		"Apps: {} of {} reachable",
		number(apps, "reachable"),
		number(apps, "total")
	);

	for (key, said) in [
		("unreachable", "unreachable"),
		("drifting", "drifting"),
		("idle", "not asked yet"),
	] {
		let listed = names(apps, key);
		if !listed.is_empty() {
			let _ = write!(out, "; {said}: {listed}");
		}
	}
	out.push_str("\n\n");

	let rows: Vec<Vec<String>> = array(home, "services")
		.iter()
		.map(|service| {
			let outcome = service.get("outcome").unwrap_or(&Value::Null);
			let (state, says) = match outcome.get("state").and_then(Value::as_str) {
				Some("on") => {
					let summary = outcome.get("summary").unwrap_or(&Value::Null);
					let facts: Vec<String> = array(summary, "facts")
						.iter()
						.map(|fact| format!("{} {}", cell(fact, "label"), number(fact, "count")))
						.collect();
					let headline = cell(summary, "headline");

					(
						cell(summary, "status"),
						if facts.is_empty() {
							headline
						} else {
							format!("{headline} ({})", facts.join(", "))
						},
					)
				}
				Some("off") => ("off".to_owned(), cell(outcome, "message")),
				Some("unavailable") => (
					"unavailable".to_owned(),
					cell(outcome, "reason").replace('_', " "),
				),
				_ => ("?".to_owned(), String::new()),
			};

			vec![cell(service, "id"), state, says]
		})
		.collect();
	out.push_str(&table(&["SERVICE", "STATE", "SAYS"], &rows));
	out.push('\n');

	match healer {
		Ok(overview) => {
			let counts = overview.get("counts").unwrap_or(&Value::Null);
			let pass = match overview.get("lastPass") {
				Some(pass @ Value::Object(_)) => format!(
					"last pass {} ({}, {})",
					age_of(pass, "finishedAt", now),
					cell(pass, "kind"),
					if pass.get("complete").and_then(Value::as_bool) == Some(true) {
						"complete"
					} else {
						"incomplete"
					}
				),
				_ => "no pass yet".to_owned(),
			};
			let _ = writeln!(
				out,
				"Healer: {pass}; {} items, {} missing, {} overdue, {} unexplained, {} incidents open",
				number(counts, "items"),
				number(counts, "missing"),
				number(counts, "overdue"),
				number(counts, "unexplained"),
				number(counts, "incidentsOpen"),
			);
		}
		Err(why) => {
			let _ = writeln!(out, "Healer: {}", clean(&why, LINE));
		}
	}

	out
}

/// `octarr incidents`: the open incidents of the healer's overview, one block each.
#[must_use]
pub fn incidents(overview: &Value, now: i64) -> String {
	let incidents = array(overview, "incidents");

	if incidents.is_empty() {
		return if overview.get("lastPass").is_some_and(Value::is_object) {
			"No open incidents.\n".to_owned()
		} else {
			"No open incidents: the healer has not finished a pass yet.\n".to_owned()
		};
	}

	let mut out = String::new();

	for incident in incidents {
		let _ = writeln!(
			out,
			"{} {}  [{}, {}]  {} items, since {}",
			cell(incident, "cause"),
			cell(incident, "causeTitle"),
			cell(incident, "state"),
			cell(incident, "priority"),
			number(incident, "items"),
			age_of(incident, "since", now),
		);
		let _ = writeln!(out, "  scope: {}", line(incident, "scope"));
		let _ = writeln!(out, "  proposal: {}", line(incident, "proposal"));
		let evidence = array(incident, "evidence")
			.iter()
			.filter_map(Value::as_str)
			.map(|fact| clean(fact, CELL))
			.collect::<Vec<_>>()
			.join("; ");
		if !evidence.is_empty() {
			let _ = writeln!(out, "  evidence: {}", clean(&evidence, LINE));
		}
		let _ = writeln!(out, "  key: {}", line(incident, "key"));
	}

	out
}

/// `octarr decisions`: the open decisions, the nearest deadline first, one block each.
#[must_use]
pub fn decisions(answer: &Value, now: i64) -> String {
	let open = array(answer, "open");
	let answered = array(answer, "history").len();
	let mut out = String::new();

	if open.is_empty() {
		let _ = writeln!(
			out,
			"No decisions wait. {answered} answered or defaulted recently."
		);
		return out;
	}

	for decision in open {
		let _ = writeln!(
			out,
			"{}  {}  {}  (deadline {})",
			cell(decision, "id"),
			class(decision),
			line(decision, "title"),
			age_of(decision, "deadlineAt", now),
		);
		let summary = line(decision, "summary");
		if !summary.is_empty() {
			let _ = writeln!(out, "  {summary}");
		}
		let target = decision.get("target").unwrap_or(&Value::Null);
		let _ = writeln!(
			out,
			"  {}/{}: {} {}",
			cell(decision, "service"),
			cell(decision, "playbook"),
			cell(target, "kind"),
			cell(target, "id"),
		);
		if let Some(preview) = decision
			.get("preview")
			.filter(|preview| preview.is_object())
		{
			let replaces = array(preview, "replaces");
			let size: u64 = replaces
				.iter()
				.filter_map(|replaced| replaced.get("size").and_then(Value::as_u64))
				.sum();
			let _ = writeln!(
				out,
				"  replaces: {} ({}), {}{}",
				replaces.len(),
				bytes(size),
				if preview.get("verified").and_then(Value::as_bool) == Some(true) {
					"read back from the app"
				} else {
					"NOT read back from the app"
				},
				match line(preview, "summary") {
					summary if summary.is_empty() => String::new(),
					summary => format!(": {summary}"),
				},
			);
		}
		let default = cell(decision, "defaultChoice");
		let choices: Vec<String> = array(decision, "choices")
			.iter()
			.map(|choice| {
				let id = cell(choice, "id");
				let mut shown = format!("{} ({id})", cell(choice, "label"));
				if choice.get("destructive").and_then(Value::as_bool) == Some(true) {
					shown.push_str(" deletes or replaces");
				}
				if id == default {
					shown.push_str(" default");
				}
				shown
			})
			.collect();
		let _ = writeln!(out, "  choices: {}", choices.join("; "));
	}

	let _ = writeln!(
		out,
		"{} waiting; {answered} answered or defaulted recently.",
		open.len()
	);
	out
}

/// `octarr actions`: the ledger, newest first, under the kernel's mode.
#[must_use]
pub fn actions(answer: &Value, now: i64) -> String {
	let mut out = String::new();
	let settings = answer.get("settings").unwrap_or(&Value::Null);
	let _ = write!(out, "Mode: {}", cell(settings, "mode"));
	if let Some(safe) = settings
		.get("safeMode")
		.filter(|safe| safe.get("engaged").and_then(Value::as_bool) == Some(true))
	{
		let _ = write!(out, "; SAFE MODE engaged: {}", line(safe, "reason"));
	}
	out.push_str("\n\n");

	let rows: Vec<Vec<String>> = array(answer, "actions")
		.iter()
		.map(|action| {
			let target = action.get("target").unwrap_or(&Value::Null);
			vec![
				age_of(action, "createdAt", now),
				cell(action, "id"),
				class(action),
				cell(action, "status"),
				format!("{}/{}", cell(action, "service"), cell(action, "playbook")),
				format!("{} {}", cell(target, "kind"), cell(target, "id")),
				cell(action, "description"),
			]
		})
		.collect();

	if rows.is_empty() {
		out.push_str("The ledger is empty.\n");
	} else {
		out.push_str(&table(
			&[
				"WHEN",
				"ID",
				"CLASS",
				"STATUS",
				"PLAYBOOK",
				"TARGET",
				"DESCRIPTION",
			],
			&rows,
		));
	}

	out
}

/// `octarr timeline`: each request, where it stands and since when.
#[must_use]
pub fn timeline(answer: &Value, now: i64) -> String {
	let rows: Vec<Vec<String>> = array(answer, "requests")
		.iter()
		.map(|request| {
			let stage = match request.get("ending").and_then(Value::as_str) {
				Some(ending) => format!("{} ({})", clean(ending, CELL), cell(request, "stage")),
				None => cell(request, "stage"),
			};
			let since = array(request, "stages")
				.last()
				.map_or_else(|| "-".to_owned(), |last| age_of(last, "at", now));

			vec![
				cell(request, "request"),
				cell(request, "mediaType"),
				stage,
				since,
				cell(request, "title"),
				cell(request, "nextStep"),
			]
		})
		.collect();

	if rows.is_empty() {
		return "No requests.\n".to_owned();
	}

	table(
		&["REQUEST", "TYPE", "STAGE", "SINCE", "TITLE", "NEXT STEP"],
		&rows,
	)
}

/// `octarr space`: what can be deleted, and why each.
#[must_use]
pub fn space(answer: &Value) -> String {
	let reclaimable = answer
		.get("reclaimableBytes")
		.and_then(Value::as_u64)
		.unwrap_or(0);
	let mut out = format!("Reclaimable: {}\n", bytes(reclaimable));
	let rows: Vec<Vec<String>> = array(answer, "candidates")
		.iter()
		.map(|candidate| {
			vec![
				cell(candidate, "client"),
				bytes(candidate.get("bytes").and_then(Value::as_u64).unwrap_or(0)),
				cell(candidate, "reason"),
				decision_of(candidate),
				cell(candidate, "name"),
			]
		})
		.collect();

	if rows.is_empty() {
		out.push_str("Nothing to delete.\n");
	} else {
		out.push('\n');
		out.push_str(&table(
			&["CLIENT", "SIZE", "REASON", "DECISION", "NAME"],
			&rows,
		));
	}

	out
}

/// The decision or ledger entry a candidate links to, by its id: `-` for none.
fn decision_of(candidate: &Value) -> String {
	let href = candidate
		.get("decision")
		.and_then(|decision| decision.get("href"))
		.and_then(Value::as_str)
		.unwrap_or_default();

	if let Some(id) = href.strip_prefix("/decisions#decision-") {
		clean(id, CELL)
	} else if let Some(id) = href.strip_prefix("/ledger#action-") {
		format!("action {}", clean(id, CELL))
	} else {
		"-".to_owned()
	}
}

/// The deepest an answer of no fixed shape is shown.
const DEPTH: usize = 6;

/// An answer of no fixed shape (`explain`, `completeness`): each field on a line, what it holds
/// indented under it.
#[must_use]
pub fn outline(answer: &Value) -> String {
	let mut out = String::new();
	nested(&mut out, answer, 0);
	if out.is_empty() {
		out.push_str("(nothing)\n");
	}
	out
}

fn scalar(value: &Value) -> Option<String> {
	match value {
		Value::Null => Some("-".to_owned()),
		Value::Bool(flag) => Some(flag.to_string()),
		Value::Number(number) => Some(number.to_string()),
		Value::String(text) => Some(clean(text, LINE)),
		Value::Array(_) | Value::Object(_) => None,
	}
}

fn nested(out: &mut String, value: &Value, depth: usize) {
	let indent = "  ".repeat(depth);

	if depth > DEPTH {
		let _ = writeln!(out, "{indent}…");
		return;
	}

	match value {
		Value::Object(fields) => {
			for (key, field) in fields {
				let key = clean(key, CELL);
				if let Some(shown) = scalar(field) {
					let _ = writeln!(out, "{indent}{key}: {shown}");
				} else {
					let _ = writeln!(out, "{indent}{key}:");
					nested(out, field, depth + 1);
				}
			}
		}
		Value::Array(items) => {
			for item in items {
				if let Some(shown) = scalar(item) {
					let _ = writeln!(out, "{indent}- {shown}");
				} else {
					let _ = writeln!(out, "{indent}-");
					nested(out, item, depth + 1);
				}
			}
		}
		_ => {
			if let Some(shown) = scalar(value) {
				let _ = writeln!(out, "{indent}{shown}");
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	const NOW: i64 = 1_800_000_000_000;
	const MINUTE: i64 = 60_000;

	#[test]
	fn cleans_what_a_terminal_would_obey() {
		assert_eq!(clean("Example\u{1b}[31m Show\u{7}", 50), "Example[31m Show");
		assert_eq!(clean("one\ntwo\tthree", 50), "one two three");
		assert_eq!(clean("left\u{202e}right\u{9b}", 50), "leftright");
		assert_eq!(clean("abcdefghij", 5), "abcd…");
	}

	#[test]
	fn says_ages_and_sizes_shortly() {
		assert_eq!(age(NOW, NOW - 30_000), "just now");
		assert_eq!(age(NOW, NOW - 5 * MINUTE), "5m ago");
		assert_eq!(age(NOW, NOW - 3 * 60 * MINUTE), "3h ago");
		assert_eq!(age(NOW, NOW + 2 * 24 * 60 * MINUTE), "in 2d");
		assert_eq!(bytes(512), "512 B");
		assert_eq!(bytes(1536), "1.5 KiB");
		assert_eq!(bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
	}

	#[test]
	fn lines_a_table_up_by_its_widest_cells() {
		let rows = vec![
			vec!["a".to_owned(), "long cell".to_owned(), "x".to_owned()],
			vec!["bbb".to_owned(), "c".to_owned(), "y".to_owned()],
		];

		assert_eq!(
			table(&["ONE", "TWO", "THREE"], &rows),
			"ONE  TWO        THREE\na    long cell  x\nbbb  c          y\n"
		);
	}

	#[test]
	fn shows_the_status_with_and_without_the_healer() {
		let home = json!({
			"services": [
				{"id": "healer", "title": "Healer", "link": "/healer/", "outcome": {
					"state": "on",
					"summary": {"status": "attention", "headline": "2 incidents",
						"facts": [{"label": "Items", "count": 40}]}
				}},
				{"id": "downloads", "title": "Downloads", "link": "/apps", "outcome": {
					"state": "off", "off": "disabled", "message": "Downloads is turned off."
				}}
			],
			"apps": {"total": 3, "reachable": 2, "unreachable": ["tv"], "idle": [], "drifting": []}
		});
		let overview = json!({
			"lastPass": {"kind": "full", "startedAt": NOW - 6 * MINUTE,
				"finishedAt": NOW - 5 * MINUTE, "durationMs": 100, "complete": true, "requests": 4},
			"counts": {"items": 40, "missing": 3, "overdue": 2, "unexplained": 1,
				"incidentsOpen": 2}
		});

		let shown = status(&home, Ok(&overview), NOW);

		assert!(shown.starts_with("Apps: 2 of 3 reachable; unreachable: tv\n"));
		assert!(shown.contains("healer     attention  2 incidents (Items 40)\n"));
		assert!(shown.contains("downloads  off        Downloads is turned off.\n"));
		assert!(shown.contains(
			"Healer: last pass 5m ago (full, complete); 40 items, 3 missing, 2 overdue, \
			 1 unexplained, 2 incidents open\n"
		));
		assert!(
			status(&home, Err("Healer needs a Sonarr.".to_owned()), NOW)
				.ends_with("Healer: Healer needs a Sonarr.\n")
		);
	}

	#[test]
	fn shows_each_open_incident() {
		let overview = json!({
			"lastPass": {"finishedAt": NOW},
			"incidents": [{
				"key": "queue:tv:7:F-Q9", "cause": "F-Q9", "causeTitle": "Stalled download",
				"state": "escalated", "priority": "immediate", "items": 2,
				"scope": "Example Show S01", "proposal": "Search for another release",
				"evidence": ["seeds = 0", "progress = 12"], "since": NOW - 120 * MINUTE,
				"lastSeenAt": NOW
			}]
		});

		let shown = incidents(&overview, NOW);

		assert!(
			shown.starts_with(
				"F-Q9 Stalled download  [escalated, immediate]  2 items, since 2h ago\n"
			)
		);
		assert!(shown.contains("  proposal: Search for another release\n"));
		assert!(shown.contains("  evidence: seeds = 0; progress = 12\n"));
		assert_eq!(
			incidents(&json!({"lastPass": null, "incidents": []}), NOW),
			"No open incidents: the healer has not finished a pass yet.\n"
		);
	}

	#[test]
	fn shows_a_decision_with_its_preview_and_choices() {
		let answer = json!({
			"open": [{
				"id": "dec-1", "service": "healer", "playbook": "replace-release", "class": "a3",
				"title": "Replace a broken file", "summary": "The file does not play.",
				"target": {"kind": "episode", "id": "tv:41"},
				"preview": {"summary": "Deletes one file", "verified": true,
					"replaces": [{"kind": "file", "name": "Example.mkv", "size": 2048}]},
				"choices": [
					{"id": "approve", "label": "Replace", "executes": true, "destructive": true},
					{"id": "deny", "label": "Leave it", "executes": false, "destructive": false}
				],
				"defaultChoice": "deny", "deadlineAt": NOW + 3 * 24 * 60 * MINUTE
			}],
			"history": [{}]
		});

		let shown = decisions(&answer, NOW);

		assert!(shown.starts_with("dec-1  A3  Replace a broken file  (deadline in 3d)\n"));
		assert!(shown.contains("  healer/replace-release: episode tv:41\n"));
		assert!(
			shown.contains("  replaces: 1 (2.0 KiB), read back from the app: Deletes one file\n")
		);
		assert!(shown.contains(
			"  choices: Replace (approve) deletes or replaces; Leave it (deny) default\n"
		));
		assert_eq!(
			decisions(&json!({"open": [], "history": []}), NOW),
			"No decisions wait. 0 answered or defaulted recently.\n"
		);
	}

	#[test]
	fn shows_the_ledger_under_its_mode() {
		let answer = json!({
			"actions": [{
				"id": "act-1", "service": "healer", "playbook": "retry-import", "class": "a1",
				"status": "succeeded", "target": {"kind": "download", "id": "torrents:abc"},
				"description": "Retry the import", "createdAt": NOW - 10 * MINUTE
			}],
			"settings": {"mode": "assist", "safeMode": {"engaged": true, "reason": "Too many failures"}}
		});

		let shown = actions(&answer, NOW);

		assert!(shown.starts_with("Mode: assist; SAFE MODE engaged: Too many failures\n\n"));
		assert!(shown.contains("10m ago  act-1  A1     succeeded  healer/retry-import"));
		assert!(
			actions(
				&json!({"actions": [], "settings": {"mode": "observe"}}),
				NOW
			)
			.ends_with("The ledger is empty.\n")
		);
	}

	#[test]
	fn shows_requests_on_their_way() {
		let answer = json!({"requests": [
			{"request": 12, "title": "Example Movie", "mediaType": "movie", "stage": "downloading",
				"ending": null, "nextStep": "Wait for the download",
				"stages": [{"stage": "requested", "at": NOW - 60 * MINUTE},
					{"stage": "downloading", "at": NOW - 5 * MINUTE}]},
			{"request": 13, "title": "Example Show", "mediaType": "tv", "stage": "requested",
				"ending": "declined", "nextStep": "Nothing", "stages": []}
		]});

		let shown = timeline(&answer, NOW);

		assert!(shown.contains("12       movie  downloading           5m ago  Example Movie"));
		assert!(shown.contains("13       tv     declined (requested)  -       Example Show"));
		assert_eq!(timeline(&json!({"requests": []}), NOW), "No requests.\n");
	}

	#[test]
	fn shows_what_can_be_deleted() {
		let answer = json!({
			"reclaimableBytes": 5_368_709_120_u64,
			"candidates": [
				{"client": "torrents", "hash": "abc", "name": "Example.Pack", "bytes": 1024,
					"reason": "orphan", "decision": null},
				{"client": "torrents", "hash": "def", "name": "Example.Episode", "bytes": 2048,
					"reason": "superseded", "pack": "Example.Season",
					"decision": {"label": "Decision", "href": "/decisions#decision-dec-9"}}
			]
		});

		let shown = space(&answer);

		assert!(shown.starts_with("Reclaimable: 5.0 GiB\n\n"));
		assert!(shown.contains("torrents  1.0 KiB  orphan      -         Example.Pack\n"));
		assert!(shown.contains("torrents  2.0 KiB  superseded  dec-9     Example.Episode\n"));
	}

	#[test]
	fn outlines_an_answer_of_no_fixed_shape() {
		let answer = json!({"item": "tv:41", "steps": [{"state": "wanted"}, "searched"],
			"note": null});

		assert_eq!(
			outline(&answer),
			"item: tv:41\nnote: -\nsteps:\n  -\n    state: wanted\n  - searched\n"
		);
	}
}
