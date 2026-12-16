-- What the healer observes of the pipeline, and what it makes of it. Every time is Unix
-- milliseconds. The inventory tables are rewritten per app when the app's inventory changed; the
-- clocks, items and incidents carry over from pass to pass. A source that could not be read in
-- full keeps its rows as its last complete read left them.

-- One row per reconcile pass, the latest few kept
CREATE TABLE healer_passes (
	id INTEGER PRIMARY KEY,
	kind TEXT NOT NULL CHECK (kind IN ('full', 'queue')),
	started_at INTEGER NOT NULL,
	finished_at INTEGER NOT NULL,
	duration_ms INTEGER NOT NULL,
	complete INTEGER NOT NULL,
	changed INTEGER NOT NULL,
	items INTEGER NOT NULL,
	missing INTEGER NOT NULL,
	overdue INTEGER NOT NULL,
	unexplained INTEGER NOT NULL,
	not_covered INTEGER NOT NULL,
	incidents_open INTEGER NOT NULL,
	unknown_messages INTEGER NOT NULL,
	queue_rows INTEGER NOT NULL,
	ghosts INTEGER NOT NULL,
	unknown_series INTEGER NOT NULL,
	transfers INTEGER NOT NULL,
	requests INTEGER NOT NULL,
	with_file INTEGER NOT NULL,
	stale_sources INTEGER NOT NULL,
	requests_approved INTEGER NOT NULL,
	requests_unmatched INTEGER NOT NULL
) STRICT;

-- How each app answered the last pass that asked it
CREATE TABLE healer_apps (
	name TEXT PRIMARY KEY,
	kind TEXT NOT NULL,
	reach TEXT NOT NULL,
	vpn INTEGER NOT NULL,
	inventory_hash TEXT,
	last_ok_at INTEGER,
	last_error_at INTEGER,
	observed_at INTEGER NOT NULL,
	-- Since when the library, the queue or transfer list, or the wanted list could not be read
	-- in full, while the last complete read stands in
	library_stale_since INTEGER,
	queue_stale_since INTEGER,
	wanted_stale_since INTEGER
) STRICT;

-- Each app's wanted list as its last complete read gave it, kept apart from the inventory: an id
-- the app lists that no inventory row holds stays listed, and a list read in full and empty is
-- a row here with no ids
CREATE TABLE healer_wanted_lists (
	app TEXT PRIMARY KEY,
	kind TEXT NOT NULL CHECK (kind IN ('episode', 'movie')),
	read_at INTEGER NOT NULL,
	-- Since when the list could not be read, while these ids are the last complete read's
	stale_since INTEGER
) STRICT;

CREATE TABLE healer_wanted (
	app TEXT NOT NULL,
	id INTEGER NOT NULL,
	PRIMARY KEY (app, id)
) STRICT;

CREATE TABLE healer_series (
	app TEXT NOT NULL,
	id INTEGER NOT NULL,
	item_series INTEGER NOT NULL,
	title TEXT NOT NULL,
	monitored INTEGER NOT NULL,
	tvdb_id INTEGER NOT NULL,
	path TEXT,
	runtime_minutes INTEGER NOT NULL,
	quality_profile_id INTEGER NOT NULL,
	PRIMARY KEY (app, id)
) STRICT;

-- A season with its monitored flag and what its episodes add up to
CREATE TABLE healer_seasons (
	app TEXT NOT NULL,
	series_id INTEGER NOT NULL,
	number INTEGER NOT NULL,
	monitored INTEGER NOT NULL,
	episodes INTEGER NOT NULL,
	aired INTEGER NOT NULL,
	present INTEGER NOT NULL,
	missing INTEGER NOT NULL,
	queued INTEGER NOT NULL,
	not_covered INTEGER NOT NULL,
	not_due INTEGER NOT NULL,
	overdue INTEGER NOT NULL,
	PRIMARY KEY (app, series_id, number)
) STRICT;

CREATE TABLE healer_episodes (
	app TEXT NOT NULL,
	id INTEGER NOT NULL,
	series_id INTEGER NOT NULL,
	season INTEGER NOT NULL,
	number INTEGER NOT NULL,
	title TEXT,
	air_date INTEGER,
	monitored INTEGER NOT NULL,
	has_file INTEGER NOT NULL,
	file_id INTEGER NOT NULL,
	last_search_at INTEGER,
	PRIMARY KEY (app, id)
) STRICT;

CREATE INDEX healer_episodes_series ON healer_episodes (app, series_id, season);

CREATE TABLE healer_movies (
	app TEXT NOT NULL,
	id INTEGER NOT NULL,
	item_movie INTEGER NOT NULL,
	title TEXT NOT NULL,
	year INTEGER NOT NULL,
	tmdb_id INTEGER NOT NULL,
	monitored INTEGER NOT NULL,
	has_file INTEGER NOT NULL,
	file_id INTEGER NOT NULL,
	minimum_availability TEXT NOT NULL,
	in_cinemas INTEGER,
	digital_release INTEGER,
	physical_release INTEGER,
	path TEXT,
	last_search_at INTEGER,
	PRIMARY KEY (app, id)
) STRICT;

-- A file record of an episode or a movie, with what its media info says
CREATE TABLE healer_files (
	app TEXT NOT NULL,
	kind TEXT NOT NULL CHECK (kind IN ('episode', 'movie')),
	id INTEGER NOT NULL,
	owner_id INTEGER NOT NULL,
	path TEXT,
	size INTEGER NOT NULL,
	quality TEXT,
	cutoff_unmet INTEGER NOT NULL,
	video_codec TEXT,
	audio_codec TEXT,
	audio_languages TEXT,
	subtitles TEXT,
	resolution TEXT,
	run_time TEXT,
	PRIMARY KEY (app, kind, id)
) STRICT;

-- The queue rows of every app, unknown-series rows included, each joined to its transfer or
-- marked as a ghost
CREATE TABLE healer_queue (
	app TEXT NOT NULL,
	id INTEGER NOT NULL,
	kind TEXT NOT NULL CHECK (kind IN ('episode', 'movie', 'unknown')),
	series_id INTEGER,
	episode_id INTEGER,
	movie_id INTEGER,
	season INTEGER,
	title TEXT,
	status TEXT NOT NULL,
	tracked_status TEXT NOT NULL,
	tracked_state TEXT NOT NULL,
	download_id TEXT,
	protocol TEXT NOT NULL,
	client_name TEXT,
	size INTEGER NOT NULL,
	sizeleft INTEGER NOT NULL,
	messages TEXT NOT NULL,
	added_at INTEGER,
	first_seen_at INTEGER NOT NULL,
	last_observed_at INTEGER NOT NULL,
	transfer_client TEXT,
	transfer_id TEXT,
	link TEXT NOT NULL CHECK (link IN ('joined', 'ghost', 'unchecked', 'pending')),
	absent_reads INTEGER NOT NULL,
	cause TEXT,
	PRIMARY KEY (app, id)
) STRICT;

-- The transfers of every download client, with healer's own clocks
CREATE TABLE healer_transfers (
	client TEXT NOT NULL,
	id TEXT NOT NULL,
	name TEXT NOT NULL,
	state TEXT NOT NULL,
	progress_permille INTEGER NOT NULL,
	size INTEGER NOT NULL,
	downloaded INTEGER NOT NULL,
	seeds INTEGER,
	save_path TEXT,
	category TEXT,
	added_at INTEGER,
	completed_at INTEGER,
	first_seen_at INTEGER NOT NULL,
	last_observed_at INTEGER NOT NULL,
	last_progress_at INTEGER,
	state_since INTEGER NOT NULL,
	starved_since INTEGER,
	joined INTEGER NOT NULL,
	PRIMARY KEY (client, id)
) STRICT;

-- The files of finished downloads, as the read-only inspection found them
CREATE TABLE healer_download_files (
	client TEXT NOT NULL,
	transfer_id TEXT NOT NULL,
	path TEXT NOT NULL,
	size INTEGER NOT NULL,
	links INTEGER NOT NULL,
	content TEXT NOT NULL,
	verdict TEXT NOT NULL,
	duration_ms INTEGER,
	truncated INTEGER NOT NULL,
	observed_at INTEGER NOT NULL,
	PRIMARY KEY (client, transfer_id, path)
) STRICT;

-- One row per tracked item: its state, its clocks, and whether it is overdue
CREATE TABLE healer_items (
	key TEXT PRIMARY KEY,
	kind TEXT NOT NULL CHECK (kind IN ('episode', 'movie')),
	app TEXT NOT NULL,
	series_id INTEGER,
	season INTEGER,
	episode_id INTEGER,
	movie_id INTEGER,
	state TEXT NOT NULL,
	-- Whether the item is missing: as the app's own wanted list says, when it was read
	missing INTEGER NOT NULL,
	-- Whether the app's wanted list holds it; NULL before that list was read
	wanted INTEGER,
	overdue INTEGER NOT NULL,
	cause TEXT,
	incident TEXT,
	explanation TEXT NOT NULL,
	due_at INTEGER,
	deadline_at INTEGER,
	first_seen_at INTEGER NOT NULL,
	state_since INTEGER NOT NULL,
	last_observed_at INTEGER NOT NULL,
	last_progress_at INTEGER,
	file_since INTEGER,
	listed_since INTEGER
) STRICT;

CREATE INDEX healer_items_state ON healer_items (state);

CREATE TABLE healer_incidents (
	-- What a link or a cursor names the incident by. Never given twice, so a link kept from an
	-- incident that was pruned names no later one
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

CREATE INDEX healer_incidents_open ON healer_incidents (resolved_at);

-- The settings objects of each app as last read, secrets taken out, for a later comparison
CREATE TABLE healer_settings_snapshots (
	app TEXT NOT NULL,
	name TEXT NOT NULL,
	body TEXT NOT NULL,
	hash TEXT NOT NULL,
	observed_at INTEGER NOT NULL,
	changed_at INTEGER NOT NULL,
	PRIMARY KEY (app, name)
) STRICT;

-- The messages the dictionary does not know, by source and fingerprint
CREATE TABLE healer_unknown_messages (
	source TEXT NOT NULL,
	fingerprint TEXT NOT NULL,
	skeleton TEXT NOT NULL,
	seen INTEGER NOT NULL,
	first_seen_at INTEGER NOT NULL,
	last_seen_at INTEGER NOT NULL,
	PRIMARY KEY (source, fingerprint)
) STRICT;

-- Webhook calls per app: taken, turned away, and the last event's kind
CREATE TABLE healer_webhooks (
	app TEXT PRIMARY KEY,
	received INTEGER NOT NULL,
	refused INTEGER NOT NULL,
	last_event TEXT,
	last_at INTEGER NOT NULL
) STRICT;
