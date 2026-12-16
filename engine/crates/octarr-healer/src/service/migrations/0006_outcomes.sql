-- What the healer knows after an import: each file it has seen arrive, what the checks of it
-- found, every request's way to the library, the merges it prepared, the space it could give
-- back and its verdict on each transfer. Every time is Unix milliseconds.

-- When the outcome pass last ran, and when it first took the library as it was
CREATE TABLE healer_outcome_meta (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	baselined_at INTEGER,
	last_run_at INTEGER,
	-- Why the media server's listing is not trusted this pass, when it is not
	media_outage TEXT,
	reclaimable_bytes INTEGER NOT NULL DEFAULT 0,
	held INTEGER NOT NULL DEFAULT 0,
	copies INTEGER NOT NULL DEFAULT 0
) STRICT;

-- Each episode or movie that has a file: the file it last had, and what came of it
CREATE TABLE healer_outcome_files (
	app TEXT NOT NULL,
	kind TEXT NOT NULL CHECK (kind IN ('episode', 'movie')),
	owner_id INTEGER NOT NULL,
	series_id INTEGER,
	file_id INTEGER NOT NULL,
	path TEXT NOT NULL,
	-- When this file was first seen: the import, as far as the healer can tell
	imported_at INTEGER NOT NULL,
	-- The path of the file it took the place of, for an upgrade
	replaced TEXT,
	-- The flags of the audit of the file, as words; NULL before it ran
	flags TEXT,
	checked_at INTEGER,
	in_library_at INTEGER,
	complete_at INTEGER,
	-- What became of the latest post of the import hook for this file, as healer_import_hooks
	-- has it
	hook_status TEXT,
	hook_at INTEGER,
	-- The downloads the arr's queue named for the item before the import, any of which the file
	-- may have come from: a JSON list of [client, hash]
	sources TEXT NOT NULL DEFAULT '[]',
	PRIMARY KEY (app, kind, owner_id)
) STRICT;

-- Every download the arr's queue named for an item, kept past the import so the file it brought
-- in can be traced back to the one it came from. An empty client is one the queue row was not
-- matched to.
CREATE TABLE healer_outcome_grabs (
	app TEXT NOT NULL,
	kind TEXT NOT NULL CHECK (kind IN ('episode', 'movie')),
	owner_id INTEGER NOT NULL,
	client TEXT NOT NULL DEFAULT '',
	hash TEXT NOT NULL,
	title TEXT,
	size INTEGER,
	seen_at INTEGER NOT NULL,
	PRIMARY KEY (app, kind, owner_id, client, hash)
) STRICT;

-- One post of the import hook per import, kept until the listener takes it or the tries run
-- out. Its key is the id every try carries, so a listener can drop a repeat; a later import of
-- the same item is a row of its own.
CREATE TABLE healer_import_hooks (
	key TEXT PRIMARY KEY,
	app TEXT NOT NULL,
	kind TEXT NOT NULL CHECK (kind IN ('episode', 'movie')),
	owner_id INTEGER NOT NULL,
	series_id INTEGER,
	file_id INTEGER NOT NULL,
	path TEXT NOT NULL,
	upgraded INTEGER NOT NULL,
	imported_at INTEGER NOT NULL,
	-- pending, sending, sent, refused <code>, failed, forbidden or not sent: <why>
	status TEXT NOT NULL,
	attempts INTEGER NOT NULL DEFAULT 0,
	last_attempt_at INTEGER,
	next_retry_at INTEGER NOT NULL,
	accepted_at INTEGER,
	created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX healer_import_hooks_due ON healer_import_hooks (accepted_at, next_retry_at);

-- How far each unfinished transfer had come when the healer started watching its speed
CREATE TABLE healer_swarm_watch (
	client TEXT NOT NULL,
	hash TEXT NOT NULL,
	since INTEGER NOT NULL,
	downloaded INTEGER NOT NULL,
	PRIMARY KEY (client, hash)
) STRICT;

-- A slow transfer and the faster one the arr already grabbed for the same items
CREATE TABLE healer_swaps (
	client TEXT NOT NULL,
	hash TEXT NOT NULL,
	replacement_client TEXT NOT NULL,
	replacement_hash TEXT NOT NULL,
	explanation TEXT NOT NULL,
	updated_at INTEGER NOT NULL,
	PRIMARY KEY (client, hash)
) STRICT;

-- What the checks after import found and the healer could not settle on its own
CREATE TABLE healer_outcome_findings (
	key TEXT PRIMARY KEY,
	kind TEXT NOT NULL,
	item TEXT NOT NULL,
	path TEXT,
	message TEXT NOT NULL,
	first_seen_at INTEGER NOT NULL,
	last_seen_at INTEGER NOT NULL
) STRICT;

-- Every proposal the outcome checks made, so one fact is proposed once
CREATE TABLE healer_outcome_proposals (
	playbook TEXT NOT NULL,
	target TEXT NOT NULL,
	action TEXT,
	decision TEXT,
	result TEXT NOT NULL,
	proposed_at INTEGER NOT NULL,
	PRIMARY KEY (playbook, target)
) STRICT;

-- One request's way from the request app to something playable
CREATE TABLE healer_timelines (
	request INTEGER PRIMARY KEY,
	title TEXT NOT NULL,
	media_type TEXT NOT NULL CHECK (media_type IN ('movie', 'tv')),
	-- The first time each stage was seen, by stage
	stages TEXT NOT NULL,
	ending TEXT,
	ending_at INTEGER,
	stage TEXT,
	next_step TEXT NOT NULL,
	findings TEXT NOT NULL,
	held INTEGER NOT NULL,
	updated_at INTEGER NOT NULL
) STRICT;

-- A series folded into another upstream, and the migration prepared for it
CREATE TABLE healer_merges (
	key TEXT PRIMARY KEY,
	app TEXT NOT NULL,
	survivor INTEGER NOT NULL,
	survivor_title TEXT NOT NULL,
	source INTEGER NOT NULL,
	source_title TEXT NOT NULL,
	-- The survivor's episodes the source fills, taken out of the search
	suppressed TEXT NOT NULL,
	unexplained TEXT NOT NULL,
	-- The steps, as the page shows them
	steps TEXT NOT NULL,
	-- Each source file and the survivor's episode it goes to, for the steps that follow
	placements TEXT NOT NULL,
	completes INTEGER NOT NULL,
	deletes_files INTEGER NOT NULL,
	status TEXT NOT NULL,
	updated_at INTEGER NOT NULL
) STRICT;

-- The transfers whose space could be given back, with the reason for each
CREATE TABLE healer_space (
	client TEXT NOT NULL,
	hash TEXT NOT NULL,
	name TEXT NOT NULL,
	bytes INTEGER NOT NULL,
	reason TEXT NOT NULL CHECK (reason IN ('orphan', 'superseded')),
	pack TEXT,
	explanation TEXT NOT NULL,
	PRIMARY KEY (client, hash)
) STRICT;

-- The healer's verdict on each transfer, for the Downloads page
CREATE TABLE healer_transfer_verdicts (
	client TEXT NOT NULL,
	hash TEXT NOT NULL,
	verdict TEXT NOT NULL,
	summary TEXT NOT NULL,
	-- The items it is for, as labels and links
	items TEXT NOT NULL,
	strikes INTEGER,
	deadline_at INTEGER,
	incident TEXT,
	updated_at INTEGER NOT NULL,
	PRIMARY KEY (client, hash)
) STRICT;

CREATE INDEX healer_transfer_verdicts_hash ON healer_transfer_verdicts (hash);
