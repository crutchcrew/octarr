-- What the import playbooks keep between passes. Every time is Unix milliseconds.

-- A mapping waiting for the owner, and the mapping the owner approved. The draft and the approved
-- mapping are JSON as the healer writes them.
CREATE TABLE healer_import_reviews (
	id TEXT PRIMARY KEY,
	download TEXT NOT NULL,
	fingerprint TEXT NOT NULL,
	decision TEXT,
	status TEXT NOT NULL CHECK (status IN ('open', 'approved', 'closed')),
	draft TEXT NOT NULL,
	approved TEXT,
	created_at INTEGER NOT NULL,
	approved_at INTEGER
);

CREATE INDEX healer_import_reviews_by_download ON healer_import_reviews (download);

-- The inbox links a decision to the review whose import it runs
CREATE INDEX healer_import_reviews_by_decision ON healer_import_reviews (decision);

-- The import plans the healer made itself, by the digest of the playbook and what its proposal
-- carries: an import runs only one of these
CREATE TABLE healer_import_plans (
	digest TEXT PRIMARY KEY,
	download TEXT NOT NULL,
	created_at INTEGER NOT NULL
);

-- How each step of a download's plan last went, so a step that went through is not proposed
-- again and one that did not is
CREATE TABLE healer_import_steps (
	download TEXT NOT NULL,
	step TEXT NOT NULL,
	outcome TEXT NOT NULL,
	-- The kernel's action, so a read-back the sweep settled later is seen
	action TEXT,
	at INTEGER NOT NULL,
	PRIMARY KEY (download, step)
);

-- The searches a plan makes once it released the download's queue row, kept before the release
-- is sent: the download leaves the queue, and a search that failed is tried again from here
CREATE TABLE healer_import_searches (
	download TEXT NOT NULL,
	step TEXT NOT NULL,
	app TEXT NOT NULL,
	queue_row INTEGER NOT NULL,
	proposal TEXT NOT NULL,
	attempts INTEGER NOT NULL DEFAULT 0,
	at INTEGER NOT NULL,
	PRIMARY KEY (download, step)
);

-- What each import sent, by the kernel's action, kept right before the call: the files and the
-- file each episode had then, as JSON. Its read-back reads this alone
CREATE TABLE healer_import_runs (
	action TEXT PRIMARY KEY,
	run TEXT NOT NULL
);
