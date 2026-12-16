-- The action kernel: the ledger of every write octarr makes to an app, the switches that decide
-- whether a write may happen, and the decisions that wait for the owner. Every time is an
-- integer: Unix milliseconds, UTC.

-- One row per proposed action. A row is written before the app is called and moved on after, and
-- never deleted: the triggers below refuse a delete, a change of what was asked, and a status
-- change the kernel never makes.
CREATE TABLE action_ledger (
	id TEXT NOT NULL PRIMARY KEY,
	service TEXT NOT NULL,
	playbook TEXT NOT NULL,
	class TEXT NOT NULL CHECK (class IN ('a0', 'a1', 'a2', 'a3', 'esc')),
	actor_kind TEXT NOT NULL CHECK (actor_kind IN ('playbook', 'user', 'token')),
	-- The user's or the API token's id; a playbook acts for its service
	actor_id TEXT,
	-- Who stands behind the actor: `user:<id>` for a person, `agent:<id>` for every token an
	-- admin made, whichever token it was. A decision is never approved by its proposer's principal
	actor_principal TEXT,
	target_kind TEXT NOT NULL,
	target_id TEXT NOT NULL,
	description TEXT NOT NULL,
	params_json TEXT NOT NULL,
	-- What the action would replace or remove, listed before it runs
	preview_json TEXT,
	destructive INTEGER NOT NULL CHECK (destructive IN (0, 1)),
	-- Whether the kernel let a call go out for it (a permit was minted, or will be): what the
	-- budgets and the attempt cap count. A row found already done, a shadow or a report is not
	dispatched INTEGER NOT NULL CHECK (dispatched IN (0, 1)),
	status TEXT NOT NULL CHECK (
		status IN (
			'shadow',
			'pending',
			'executing',
			'succeeded',
			'failed',
			'blocked',
			'undone',
			'needs_reverify'
		)
	),
	-- The guard that stopped it, or what the read-back found wrong
	guard_reason TEXT,
	-- What the attempt cap counts by: the service, the playbook and the target
	attempt_key TEXT NOT NULL,
	undo_payload_json TEXT,
	-- The row this one undid
	undo_of TEXT REFERENCES action_ledger (id),
	-- The decision that approved it, and who answered it
	decision_id TEXT,
	approved_by_kind TEXT CHECK (approved_by_kind IN ('user', 'token')),
	approved_by_id TEXT,
	-- What the read-back after the call found, in words
	result TEXT,
	created_at INTEGER NOT NULL,
	updated_at INTEGER NOT NULL,
	completed_at INTEGER,
	CHECK (actor_kind = 'playbook' OR actor_id IS NOT NULL)
) STRICT;

CREATE INDEX action_ledger_created_at ON action_ledger (created_at);
CREATE INDEX action_ledger_status ON action_ledger (status);
CREATE INDEX action_ledger_class_created_at ON action_ledger (class, created_at);
CREATE INDEX action_ledger_attempt_key ON action_ledger (attempt_key, created_at);
CREATE INDEX action_ledger_service_playbook ON action_ledger (service, playbook);
CREATE INDEX action_ledger_undo_of ON action_ledger (undo_of);

-- One dispatched run per decision, however often an answer is retried or recovered
CREATE UNIQUE INDEX action_ledger_one_run_per_decision ON action_ledger (decision_id)
WHERE decision_id IS NOT NULL AND dispatched = 1;

-- One undo on its way or done per action, whoever asks for it at the same time
CREATE UNIQUE INDEX action_ledger_one_undo ON action_ledger (undo_of)
WHERE undo_of IS NOT NULL AND status IN ('pending', 'executing', 'needs_reverify', 'succeeded');

CREATE TRIGGER action_ledger_no_delete
BEFORE DELETE ON action_ledger
BEGIN
	SELECT RAISE(ABORT, 'the action ledger is never deleted from');
END;

CREATE TRIGGER action_ledger_request_is_fixed
BEFORE UPDATE OF
	id,
	service,
	playbook,
	class,
	actor_kind,
	actor_id,
	target_kind,
	target_id,
	description,
	params_json,
	preview_json,
	destructive,
	attempt_key,
	undo_of,
	created_at
ON action_ledger
BEGIN
	SELECT RAISE(ABORT, 'what an action asked for never changes');
END;

CREATE TRIGGER action_ledger_transitions
BEFORE UPDATE OF status ON action_ledger
WHEN NEW.status <> OLD.status AND NOT (
	(OLD.status = 'pending' AND NEW.status IN ('executing', 'blocked', 'failed', 'needs_reverify'))
	OR (OLD.status = 'executing' AND NEW.status IN ('succeeded', 'failed', 'needs_reverify'))
	OR (OLD.status = 'needs_reverify' AND NEW.status IN ('succeeded', 'failed'))
	OR (OLD.status = 'succeeded' AND NEW.status = 'undone')
)
BEGIN
	SELECT RAISE(ABORT, 'the action ledger does not move that way');
END;

-- The one row of switches: the global mode, which no playbook's own mode can go past, the
-- safe-mode latch, and the key one-tap answers are signed with.
CREATE TABLE action_settings (
	id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
	-- `observe` sends nothing; `assist` runs A1 and asks for A2 and A3; `auto` runs A1 and A2
	mode TEXT NOT NULL CHECK (mode IN ('observe', 'assist', 'auto')),
	safe_mode_engaged INTEGER NOT NULL CHECK (safe_mode_engaged IN (0, 1)),
	safe_mode_reason TEXT,
	safe_mode_engaged_at INTEGER,
	-- `user:<id>`, `token:<id>` or `kernel`
	safe_mode_engaged_by TEXT,
	safe_mode_cleared_by TEXT,
	safe_mode_cleared_at INTEGER,
	one_tap_key TEXT NOT NULL,
	updated_at INTEGER NOT NULL,
	updated_by TEXT
) STRICT;

-- A fresh install watches before it acts
INSERT INTO action_settings (id, mode, safe_mode_engaged, one_tap_key, updated_at)
VALUES (1, 'observe', 0, lower(hex(randomblob(32))), 0);

-- A service's or a playbook's own mode, which only narrows the global one. An empty playbook is
-- the whole service.
CREATE TABLE action_modes (
	service TEXT NOT NULL,
	playbook TEXT NOT NULL,
	mode TEXT NOT NULL CHECK (mode IN ('off', 'observe', 'assist', 'auto')),
	updated_at INTEGER NOT NULL,
	updated_by TEXT NOT NULL,
	PRIMARY KEY (service, playbook)
) STRICT, WITHOUT ROWID;

-- An owner's standing answer for one thing (a series, a download), as the playbook's handler names
-- it: `always` lets an A1 or A2 action that destroys nothing run without a decision, `never`
-- blocks the playbook there. Each comes from a person answering a decision.
CREATE TABLE action_rules (
	id TEXT NOT NULL PRIMARY KEY,
	service TEXT NOT NULL,
	playbook TEXT NOT NULL,
	-- What kind of thing the rule covers, and which one
	scope TEXT NOT NULL,
	target TEXT NOT NULL,
	policy TEXT NOT NULL CHECK (policy IN ('always', 'never')),
	decision_id TEXT,
	created_at INTEGER NOT NULL,
	created_by TEXT NOT NULL,
	UNIQUE (service, playbook, scope, target)
) STRICT;

-- The decision inbox: an action the kernel holds until a person picks one of its answers, the
-- answer it falls back to at the deadline, and when the reminders went out. Answered rows stay.
CREATE TABLE decisions (
	id TEXT NOT NULL PRIMARY KEY,
	service TEXT NOT NULL,
	incident_key TEXT,
	playbook TEXT NOT NULL,
	class TEXT NOT NULL CHECK (class IN ('a0', 'a1', 'a2', 'a3', 'esc')),
	title TEXT NOT NULL,
	summary TEXT NOT NULL,
	preview_json TEXT,
	choices_json TEXT NOT NULL,
	default_choice TEXT NOT NULL,
	deadline_at INTEGER NOT NULL,
	reminded_24h_at INTEGER,
	reminded_72h_at INTEGER,
	status TEXT NOT NULL CHECK (
		status IN ('open', 'answered', 'default_applied', 'expired', 'cancelled')
	),
	proposed_by_kind TEXT NOT NULL CHECK (proposed_by_kind IN ('playbook', 'user', 'token')),
	proposed_by_id TEXT,
	proposed_by_principal TEXT,
	answered_by_kind TEXT CHECK (answered_by_kind IN ('user', 'token', 'kernel')),
	answered_by_id TEXT,
	chosen TEXT,
	-- `always` or `never`, when the answer asked for a rule
	remember TEXT CHECK (remember IN ('always', 'never')),
	-- `page`, `api`, `one_tap` or `deadline`
	answered_via TEXT,
	one_tap_allowed INTEGER NOT NULL CHECK (one_tap_allowed IN (0, 1)),
	-- The SHA-256 of the one-tap nonce, cleared once the decision is answered
	one_tap_token_hash TEXT,
	-- The action as it was proposed, run as it is once approved
	proposal_json TEXT NOT NULL,
	-- What an answer that runs the action left to do: `pending` from the moment it is recorded,
	-- in the same transaction, until the run is in the ledger; then `done`
	execution TEXT CHECK (execution IN ('pending', 'done')),
	-- The ledger row the answer led to
	action_id TEXT,
	created_at INTEGER NOT NULL,
	answered_at INTEGER,
	CHECK (proposed_by_kind = 'playbook' OR proposed_by_id IS NOT NULL),
	CHECK (one_tap_allowed = 0 OR class IN ('a1', 'a2')),
	CHECK (execution IS NULL OR status = 'answered')
) STRICT;

CREATE INDEX decisions_status_deadline ON decisions (status, deadline_at);
CREATE INDEX decisions_created_at ON decisions (created_at);

CREATE TRIGGER decisions_no_delete
BEFORE DELETE ON decisions
BEGIN
	SELECT RAISE(ABORT, 'a decision is never deleted');
END;

CREATE TRIGGER decisions_answered_once
BEFORE UPDATE OF status ON decisions
WHEN OLD.status <> 'open' AND NEW.status <> OLD.status
BEGIN
	SELECT RAISE(ABORT, 'a decision is answered once');
END;

-- What the owner is to be told about the inbox, kept until a notification channel sends it: a new
-- decision, its reminders, and the default that applied. The one-tap links live here and nowhere
-- a proposer can read them.
CREATE TABLE decision_notifications (
	id TEXT NOT NULL PRIMARY KEY,
	decision_id TEXT NOT NULL REFERENCES decisions (id),
	kind TEXT NOT NULL CHECK (
		kind IN ('created', 'reminder_24h', 'reminder_72h', 'reminder_weekly', 'defaulted')
	),
	-- When it was due: a reminder late for the sweep keeps the time it was meant for
	due_at INTEGER NOT NULL,
	-- The one-tap links for the answers that destroy nothing, as `[{choice, path}]`
	links_json TEXT NOT NULL,
	created_at INTEGER NOT NULL,
	-- When a channel took it. A line for the digest is taken only once the digest went out
	sent_at INTEGER,
	-- When it became a line of the next digest: it waits there, and is not sent on its own
	queued_at INTEGER,
	-- The tries a channel refused, and when it may be tried again: one that keeps failing
	-- waits longer each time and leaves room for the others
	attempts INTEGER NOT NULL DEFAULT 0,
	next_attempt_at INTEGER,
	UNIQUE (decision_id, kind, due_at)
) STRICT;

CREATE INDEX decision_notifications_unsent ON decision_notifications (sent_at, due_at);

-- What is down, as the services and the engine's probes say: kept here so the transaction that
-- admits a write reads it with the mode and safe mode, at the same moment
CREATE TABLE action_outages (
	source TEXT NOT NULL PRIMARY KEY,
	reason TEXT NOT NULL,
	since INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- When the attempt cap of a playbook at a target starts counting again: only after an owner says
-- so. The cap never lapses by itself
CREATE TABLE action_attempt_resets (
	attempt_key TEXT NOT NULL PRIMARY KEY,
	reset_at INTEGER NOT NULL,
	reset_by TEXT NOT NULL
) STRICT, WITHOUT ROWID;

-- The agent an API token is for, as the admin who made it named the agent: every token of one
-- agent is one proposer, whoever made it, so none of them answers what another proposed. A token
-- made for no agent is an agent of its own.
ALTER TABLE api_tokens ADD COLUMN agent TEXT CHECK (
	agent IS NULL OR (length(agent) BETWEEN 1 AND 64 AND agent NOT GLOB '*[^a-z0-9._-]*')
);
