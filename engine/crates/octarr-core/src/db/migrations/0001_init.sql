-- The head's own tables. Every time is an integer: Unix milliseconds, UTC.

CREATE TABLE settings (
	key TEXT NOT NULL PRIMARY KEY,
	value TEXT NOT NULL,
	updated_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- One row per finished run of a job, whatever its outcome.
CREATE TABLE job_runs (
	id INTEGER PRIMARY KEY,
	owner TEXT NOT NULL,
	job TEXT NOT NULL,
	started_at INTEGER NOT NULL,
	ended_at INTEGER NOT NULL,
	duration_ms INTEGER NOT NULL,
	outcome TEXT NOT NULL CHECK (outcome IN ('succeeded', 'failed', 'timed_out', 'panicked', 'stopped')),
	error TEXT
) STRICT;

CREATE INDEX job_runs_by_job ON job_runs (owner, job, ended_at);
CREATE INDEX job_runs_by_end ON job_runs (ended_at);

-- Who is running a job right now. A row whose expires_at has passed is free to take.
CREATE TABLE job_leases (
	owner TEXT NOT NULL,
	job TEXT NOT NULL,
	holder TEXT NOT NULL,
	acquired_at INTEGER NOT NULL,
	expires_at INTEGER NOT NULL,
	PRIMARY KEY (owner, job)
) STRICT, WITHOUT ROWID;
