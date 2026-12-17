//! The incidents on record, filtered, and one incident in full.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use octarr_core::db::rusqlite::{Connection, OptionalExtension as _, params};
use octarr_core::db::{DbError, ServiceDatabase};

use crate::cause::{Area, Cause};
use crate::diagnose::{Incident, IncidentState};
use crate::store::item_key;

use super::answers::{
	AffectedItem, FilterOption, IncidentDetail, IncidentFilters, IncidentSummary, IncidentsAnswer,
};
use super::prose;
use super::query::{BadQuery, Values};

/// The states a list may be filtered by, beside `active` and `all`.
const STATES: [IncidentState; 5] = [
	IncidentState::Open,
	IncidentState::Acting,
	IncidentState::NeedsDecision,
	IncidentState::Escalated,
	IncidentState::Resolved,
];

/// The most incidents a page lists when `limit` is not given, and at all.
const LIMIT: i64 = 100;
const LIMIT_MOST: i64 = 500;

/// Keyset pagination uses the same order as the list, including priority and impact when
/// requested. Only numbers go in the URL, never a title or a private download identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum After {
	Oldest(i64, i64),
	Priority(u8, Reverse<i64>, Reverse<i64>, i64),
}

impl After {
	fn of(one: &IncidentSummary, prioritize: bool) -> Self {
		if !prioritize {
			return Self::Oldest(one.since, one.id);
		}
		let rank = match one.state.as_str() {
			"resolved" => 4,
			"acting" => 3,
			"needs_decision" | "escalated" => 0,
			_ if one.priority == "immediate" => 1,
			_ => 2,
		};
		let impact = if rank == 4 { 0 } else { one.items };
		Self::Priority(
			rank,
			Reverse(impact),
			Reverse(one.resolved_at.unwrap_or(one.since)),
			one.id,
		)
	}

	fn cursor(self) -> String {
		match self {
			Self::Oldest(since, id) => format!("{since}:{id}"),
			Self::Priority(rank, Reverse(items), Reverse(at), id) => {
				format!("{rank}:{items}:{at}:{id}")
			}
		}
	}

	fn parse(cursor: &str, prioritize: bool) -> Option<Self> {
		let mut parts = cursor.split(':');
		let first = parts.next()?;
		let second = parts.next()?.parse().ok()?;
		let parsed = if prioritize {
			Self::Priority(
				first.parse().ok()?,
				Reverse(second),
				Reverse(parts.next()?.parse().ok()?),
				parts.next()?.parse().ok()?,
			)
		} else {
			Self::Oldest(first.parse().ok()?, second)
		};
		parts.next().is_none().then_some(parsed)
	}
}

/// How `GET /incidents/{reference}` names an incident: by its id, or by its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
	Id(i64),
	Key(String),
}

impl Reference {
	/// The incident `text` names: a whole number is an id, anything else a key, which always
	/// holds a `:`.
	#[must_use]
	pub fn of(text: String) -> Self {
		text.parse().map_or(Self::Key(text), Self::Id)
	}
}

/// Where the page of `GET /incidents` starts, from its `after`.
pub fn after(values: &Values) -> Result<Option<After>, BadQuery> {
	values
		.given("after")?
		.map(|cursor| {
			After::parse(&cursor, values.flag("prioritize")?)
				.ok_or_else(|| BadQuery("`after` is no cursor this list gave.".to_owned()))
		})
		.transpose()
}

/// The filters of `GET /incidents`, from its query.
pub fn filters(values: &Values) -> Result<IncidentFilters, BadQuery> {
	let mut allowed = vec!["active", "all"];
	allowed.extend(STATES.iter().map(|state| state.as_str()));
	let status = values
		.one_of("status", &allowed)?
		.unwrap_or_else(|| "active".to_owned());
	let cause = values.text("cause")?;
	if let Some(cause) = &cause {
		Cause::from_id(cause)
			.map_err(|_| BadQuery("`cause` is no cause of the catalogue.".to_owned()))?;
	}
	let stages: Vec<&str> = Area::ALL.iter().map(|area| area.as_str()).collect();

	Ok(IncidentFilters {
		prioritize: values.flag("prioritize")?,
		status,
		cause,
		app: values.text("app")?,
		stage: values.one_of("stage", &stages)?,
		limit: values.limit(LIMIT, LIMIT_MOST)?,
	})
}

/// An incident as the table holds it, read back.
struct Stored {
	id: i64,
	incident: Incident,
	scope: String,
	resolved_at: Option<i64>,
	since: i64,
	opened_at: i64,
	last_seen_at: i64,
}

/// The incidents `only` names, or every one, in the list's order.
fn stored(connection: &Connection, only: Option<&Reference>) -> Result<Vec<Stored>, DbError> {
	let (id, key) = match only {
		Some(Reference::Id(id)) => (Some(*id), None),
		Some(Reference::Key(key)) => (None, Some(key.as_str())),
		None => (None, None),
	};
	let mut statement = connection.prepare(
		"SELECT id, body, scope, resolved_at, since, opened_at, last_seen_at, state
		FROM healer_incidents
		WHERE (?1 IS NULL OR id = ?1) AND (?2 IS NULL OR key = ?2)
		ORDER BY since, id",
	)?;
	let rows = statement
		.query_map(params![id, key], |row| {
			Ok((
				row.get::<_, i64>(0)?,
				row.get::<_, String>(1)?,
				row.get::<_, String>(2)?,
				row.get::<_, Option<i64>>(3)?,
				[
					row.get::<_, i64>(4)?,
					row.get::<_, i64>(5)?,
					row.get::<_, i64>(6)?,
				],
				row.get::<_, String>(7)?,
			))
		})?
		.collect::<Result<Vec<_>, _>>()?;

	Ok(rows
		.into_iter()
		// A body an older version wrote that this one cannot read is left out, not an error
		.filter_map(
			|(id, body, scope, resolved_at, [since, opened_at, last_seen_at], state)| {
				let mut incident = serde_json::from_str::<Incident>(&body).ok()?;
				// The table's state is the last word: a pass that resolved it wrote no new body
				if state == "resolved" {
					incident.state = IncidentState::Resolved;
				}
				Some(Stored {
					id,
					incident,
					scope,
					resolved_at,
					since,
					opened_at,
					last_seen_at,
				})
			},
		)
		.collect())
}

struct NamedItem {
	app: String,
	title: String,
}

fn named_items(connection: &Connection) -> Result<BTreeMap<String, NamedItem>, DbError> {
	let mut statement = connection.prepare(&format!(
		"SELECT i.key, i.app, s.title, e.season, e.number, m.title, m.year
		FROM healer_items i {}",
		super::ITEM_NAMES
	))?;
	let found = statement
		.query_map([], |row| {
			Ok((
				row.get(0)?,
				NamedItem {
					app: row.get(1)?,
					title: super::title(row, 2)?,
				},
			))
		})?
		.collect::<Result<BTreeMap<_, _>, _>>()?;
	Ok(found)
}

fn summary(stored: &Stored, names: &BTreeMap<String, NamedItem>) -> IncidentSummary {
	let incident = &stored.incident;
	let affected = incident
		.items
		.iter()
		.filter_map(|item| names.get(&item_key(*item)));
	let example = affected.clone().next().map(|item| item.title.clone());
	let apps: BTreeSet<_> = affected.map(|item| item.app.clone()).collect();

	IncidentSummary {
		example,
		id: stored.id,
		key: incident.key.to_string(),
		cause: incident.cause.id().to_owned(),
		cause_title: incident.cause.description().to_owned(),
		stage: incident.cause.area().as_str().to_owned(),
		state: incident.state.as_str().to_owned(),
		priority: format!("{:?}", incident.priority).to_lowercase(),
		items: i64::try_from(incident.items.len()).unwrap_or(i64::MAX),
		scope: stored.scope.clone(),
		apps: apps.into_iter().collect(),
		proposal: incident.proposal.summary.clone(),
		proposal_class: incident.proposal.class.as_str().to_owned(),
		since: stored.since,
		last_seen_at: stored.last_seen_at,
		resolved_at: stored.resolved_at,
	}
}

fn matches(one: &IncidentSummary, filters: &IncidentFilters) -> bool {
	let status = match filters.status.as_str() {
		"all" => true,
		"active" => one.state != "resolved",
		state => one.state == state,
	};
	status
		&& filters
			.cause
			.as_ref()
			.is_none_or(|cause| one.cause == *cause)
		&& filters
			.stage
			.as_ref()
			.is_none_or(|stage| one.stage == *stage)
		&& filters
			.app
			.as_ref()
			.is_none_or(|app| one.apps.iter().any(|one| one == app))
}

/// Counts of `value` over `all`, labelled by `label`, in the order first seen sorted by value.
fn options<'a>(
	all: impl Iterator<Item = &'a str>,
	label: impl Fn(&str) -> String,
) -> Vec<FilterOption> {
	let mut counts: BTreeMap<String, i64> = BTreeMap::new();
	for value in all {
		*counts.entry(value.to_owned()).or_default() += 1;
	}
	counts
		.into_iter()
		.map(|(value, count)| FilterOption {
			label: label(&value),
			value,
			count,
		})
		.collect()
}

/// The page of the incidents that match `filters` that starts after `after`.
pub async fn list(
	db: &ServiceDatabase,
	filters: IncidentFilters,
	after: Option<After>,
) -> Result<IncidentsAnswer, DbError> {
	db.read(move |connection| {
		let apps = named_items(connection)?;
		let all: Vec<IncidentSummary> = stored(connection, None)?
			.iter()
			.map(|one| summary(one, &apps))
			.collect();
		let spoken = |value: &str| {
			let words = value.replace('_', " ");
			let mut chars = words.chars();
			chars.next().map_or_else(String::new, |first| {
				first.to_uppercase().chain(chars).collect()
			})
		};

		let total = i64::try_from(all.len()).unwrap_or(i64::MAX);
		let states = options(all.iter().map(|one| one.state.as_str()), spoken);
		let causes = options(all.iter().map(|one| one.cause.as_str()), |id| {
			Cause::from_id(id).map_or_else(
				|_| id.to_owned(),
				|cause| format!("{id}: {}", cause.description()),
			)
		});
		let areas = options(all.iter().map(|one| one.stage.as_str()), spoken);
		let app_names = options(
			all.iter()
				.flat_map(|one| one.apps.iter().map(String::as_str)),
			str::to_owned,
		);
		let (incidents, matched, next_cursor) = page(all, &filters, after.as_ref());

		Ok(IncidentsAnswer {
			filters,
			incidents,
			total,
			matched,
			next_cursor,
			states,
			causes,
			stages: areas,
			apps: app_names,
		})
	})
	.await
}

/// The page of `all` that matches `filters` and starts after `after`, with how many match in
/// all and where the next page starts.
fn page(
	all: Vec<IncidentSummary>,
	filters: &IncidentFilters,
	after: Option<&After>,
) -> (Vec<IncidentSummary>, i64, Option<String>) {
	let mut matching: Vec<IncidentSummary> = all
		.into_iter()
		.filter(|one| matches(one, filters))
		.collect();
	if filters.prioritize {
		matching.sort_by_key(|one| After::of(one, true));
	}
	let matched = i64::try_from(matching.len()).unwrap_or(i64::MAX);
	let limit = usize::try_from(filters.limit).unwrap_or(usize::MAX);
	let mut incidents: Vec<IncidentSummary> = matching
		.into_iter()
		.filter(|one| after.is_none_or(|after| *after < After::of(one, filters.prioritize)))
		.take(limit.saturating_add(1))
		.collect();
	let next_cursor = if incidents.len() > limit {
		incidents.truncate(limit);
		incidents
			.last()
			.map(|last| After::of(last, filters.prioritize).cursor())
	} else {
		None
	};

	(incidents, matched, next_cursor)
}

/// The items of an incident, named as the library names them.
fn affected(connection: &Connection, incident: &Incident) -> Result<Vec<AffectedItem>, DbError> {
	let mut statement = connection.prepare(&format!(
		"SELECT i.app, i.state, i.overdue, i.explanation, s.title, e.season, e.number,
			m.title, m.year
		FROM healer_items i {}
		WHERE i.key = ?1",
		super::ITEM_NAMES
	))?;
	let mut items = Vec::with_capacity(incident.items.len());

	for item in &incident.items {
		let key = item_key(*item);
		let kind = if key.starts_with("movie") {
			"movie"
		} else {
			"episode"
		};
		let row = statement
			.query_row([&key], |row| {
				Ok((
					row.get::<_, String>(0)?,
					row.get::<_, String>(1)?,
					row.get::<_, i64>(2)? != 0,
					row.get::<_, String>(3)?,
					super::title(row, 4)?,
				))
			})
			.optional()?;
		items.push(match row {
			Some((app, state, overdue, explanation, title)) => AffectedItem {
				key,
				app: Some(app),
				kind: kind.to_owned(),
				title,
				state: Some(state),
				overdue,
				explanation: Some(explanation),
			},
			None => AffectedItem {
				key,
				app: None,
				kind: kind.to_owned(),
				title: "An item no longer tracked".to_owned(),
				state: None,
				overdue: false,
				explanation: None,
			},
		});
	}

	Ok(items)
}

/// One incident in full; `None` when none has that id or key.
pub async fn detail(
	db: &ServiceDatabase,
	reference: Reference,
) -> Result<Option<IncidentDetail>, DbError> {
	db.read(move |connection| {
		let Some(one) = stored(connection, Some(&reference))?.into_iter().next() else {
			return Ok(None);
		};
		let apps = named_items(connection)?;
		let incident = &one.incident;

		Ok(Some(IncidentDetail {
			summary: summary(&one, &apps),
			cause_description: incident.cause.description().to_owned(),
			explanation: prose::incident(
				incident,
				&one.scope,
				prose::Times {
					since: one.since,
					last_seen_at: one.last_seen_at,
					resolved_at: one.resolved_at,
				},
			),
			opened_at: one.opened_at,
			failed_verifications: i64::from(incident.failed_verifications),
			evidence: prose::evidence(incident),
			items: affected(connection, incident)?,
			proposal: prose::shadow(&incident.proposal),
		}))
	})
	.await
}
