-- Gives each incident an id of its own that a link or a cursor names it by, never given twice:
-- a link kept from an incident that was pruned names no later one. The table is built again with
-- the id, and each incident keeps the row id it had, so nothing that named one moves.

CREATE TABLE healer_incidents_next (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	key TEXT NOT NULL UNIQUE,
	cause TEXT NOT NULL,
	state TEXT NOT NULL,
	priority TEXT NOT NULL,
	items INTEGER NOT NULL,
	scope TEXT NOT NULL,
	evidence TEXT NOT NULL,
	proposal TEXT NOT NULL,
	opened_at INTEGER NOT NULL,
	since INTEGER NOT NULL,
	last_seen_at INTEGER NOT NULL,
	resolved_at INTEGER,
	-- The whole incident, for the passes after a restart to carry on with
	body TEXT NOT NULL
) STRICT;

INSERT INTO healer_incidents_next (
	id, key, cause, state, priority, items, scope, evidence, proposal, opened_at, since,
	last_seen_at, resolved_at, body
)
SELECT
	rowid, key, cause, state, priority, items, scope, evidence, proposal, opened_at, since,
	last_seen_at, resolved_at, body
FROM healer_incidents
ORDER BY rowid;

DROP TABLE healer_incidents;

ALTER TABLE healer_incidents_next RENAME TO healer_incidents;

CREATE INDEX healer_incidents_open ON healer_incidents (resolved_at);
