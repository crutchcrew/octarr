-- What the healer's playbooks and reconcilers keep between passes: the alias table, the stopgap
-- ledger, the forced grabs waiting for their file check, the reconcilers' incidents, the contract
-- each app was last checked against, the desired state as loaded and what it found, and the
-- watched objects with the outside changes found in them. Every time is Unix milliseconds. Every
-- object body here was masked before it was written: none holds a credential.

-- Titles of a show beside the library's own: added by the owner, or learned from a grab the owner
-- approved
CREATE TABLE healer_aliases (
	app TEXT NOT NULL,
	series_id INTEGER NOT NULL,
	title TEXT NOT NULL,
	source TEXT NOT NULL CHECK (source IN ('owner', 'learned')),
	added_at INTEGER NOT NULL,
	added_by TEXT,
	PRIMARY KEY (app, series_id, title)
) STRICT;

-- Below-profile files put in place while nothing the profile accepts exists, until a verified
-- upgrade retires each
CREATE TABLE healer_stopgaps (
	key TEXT PRIMARY KEY,
	app TEXT NOT NULL,
	item TEXT NOT NULL,
	release_title TEXT NOT NULL,
	broken TEXT NOT NULL,
	grabbed_at INTEGER NOT NULL,
	checked_at INTEGER,
	retired_at INTEGER,
	action_id TEXT
) STRICT;

-- Forced grabs, held open until each imported file proves to have audio in the title's own language
CREATE TABLE healer_forced_grabs (
	action_id TEXT PRIMARY KEY,
	app TEXT NOT NULL,
	item TEXT NOT NULL,
	episodes TEXT NOT NULL,
	original_language TEXT,
	runtime_minutes INTEGER,
	write TEXT NOT NULL,
	state TEXT NOT NULL CHECK (state IN ('waiting', 'verified', 'reopened', 'dropped')),
	reason TEXT,
	opened_at INTEGER NOT NULL,
	checked_at INTEGER,
	closed_at INTEGER
) STRICT;

-- Items no release the profile accepts exists for: since when, the searches that found only
-- rejected releases, whether the owner asked to fill it now, and what the last search offered
CREATE TABLE healer_dead_ends (
	app TEXT NOT NULL,
	item TEXT NOT NULL,
	title TEXT NOT NULL,
	original_language TEXT,
	since INTEGER NOT NULL,
	searches TEXT NOT NULL,
	fill_now INTEGER NOT NULL DEFAULT 0,
	next TEXT NOT NULL,
	offers TEXT NOT NULL,
	episodes TEXT NOT NULL,
	updated_at INTEGER NOT NULL,
	PRIMARY KEY (app, item)
) STRICT;

-- Dead ends grouped by the rule that blocks them, as the last release pass advised
CREATE TABLE healer_advice (
	app TEXT NOT NULL,
	rules TEXT NOT NULL,
	items INTEGER NOT NULL,
	releases INTEGER NOT NULL,
	advice TEXT NOT NULL,
	advised_at INTEGER NOT NULL,
	PRIMARY KEY (app, rules)
) STRICT;

-- The reconcilers' incidents: one row per key, opened once however often it is seen again
CREATE TABLE healer_runtime_incidents (
	key TEXT PRIMARY KEY,
	cause TEXT NOT NULL,
	summary TEXT NOT NULL,
	detail TEXT NOT NULL,
	opened_at INTEGER NOT NULL,
	last_seen_at INTEGER NOT NULL,
	resolved_at INTEGER,
	seen INTEGER NOT NULL
) STRICT;

CREATE INDEX healer_runtime_incidents_open ON healer_runtime_incidents (resolved_at);

-- Each app's version as last read, and what the contract check found at it
CREATE TABLE healer_contracts (
	app TEXT PRIMARY KEY,
	kind TEXT NOT NULL,
	version TEXT NOT NULL,
	status TEXT NOT NULL CHECK (status IN ('ok', 'drift')),
	drift TEXT NOT NULL,
	checked_at INTEGER NOT NULL
) STRICT;

-- The desired state as last loaded: its hash and its assertions, or why it was refused
CREATE TABLE healer_desired (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	source TEXT,
	hash TEXT,
	assertions TEXT NOT NULL,
	error TEXT,
	loaded_at INTEGER NOT NULL
) STRICT;

-- What the last evaluation of the desired state found, one row per finding
CREATE TABLE healer_drift (
	position INTEGER PRIMARY KEY,
	cause TEXT NOT NULL,
	subject TEXT NOT NULL,
	key TEXT NOT NULL,
	diff TEXT NOT NULL,
	remedy TEXT NOT NULL CHECK (remedy IN ('enforce', 'recommend', 'escalate')),
	detail TEXT NOT NULL,
	action_id TEXT,
	evaluated_at INTEGER NOT NULL
) STRICT;

-- The watched objects as last read, masked, and how each kind's read went
CREATE TABLE healer_watched (
	app TEXT NOT NULL,
	kind TEXT NOT NULL,
	id TEXT NOT NULL,
	body TEXT NOT NULL,
	whole INTEGER NOT NULL CHECK (whole IN (0, 1)),
	PRIMARY KEY (app, kind, id)
) STRICT;

CREATE TABLE healer_watched_reads (
	app TEXT NOT NULL,
	kind TEXT NOT NULL,
	read TEXT NOT NULL CHECK (read IN ('complete', 'incomplete', 'failed')),
	PRIMARY KEY (app, kind)
) STRICT;

-- When the watched objects were last read: the revision the next comparison starts from
CREATE TABLE healer_watched_at (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	revision INTEGER NOT NULL
) STRICT;

-- Objects the healer created itself, such as a recreated indexer, so the next comparison does
-- not take one for a change made outside
CREATE TABLE healer_own_created (
	app TEXT NOT NULL,
	kind TEXT NOT NULL,
	id TEXT NOT NULL,
	revision INTEGER NOT NULL,
	PRIMARY KEY (app, kind, id)
) STRICT;

-- Changes made outside octarr, masked before and after, with the offer to put each back
CREATE TABLE healer_outside_changes (
	id INTEGER PRIMARY KEY,
	app TEXT NOT NULL,
	object_kind TEXT NOT NULL,
	object_id TEXT NOT NULL,
	change TEXT NOT NULL CHECK (change IN ('added', 'deleted', 'modified')),
	before TEXT,
	after TEXT,
	fields TEXT NOT NULL,
	restore TEXT NOT NULL,
	urgent INTEGER NOT NULL CHECK (urgent IN (0, 1)),
	detected_at INTEGER NOT NULL,
	restore_action TEXT,
	restore_status TEXT
) STRICT;

CREATE INDEX healer_outside_changes_detected ON healer_outside_changes (detected_at);
