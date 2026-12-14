-- API tokens: what a script signs in with under /api/v1/. A token reads oct_<id>_<secret>; only
-- the id and the SHA-256 of the secret are stored, so a copy of the database opens nothing. Every
-- time is an integer: Unix milliseconds, UTC.
CREATE TABLE api_tokens (
	id TEXT NOT NULL PRIMARY KEY,
	secret_hash TEXT NOT NULL,
	name TEXT NOT NULL,
	-- What the token may do, space-separated: read, act:a1, act:a2, approve
	scopes TEXT NOT NULL,
	-- A token acts for the admin who made it, and goes with their account
	created_by TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
	created_at INTEGER NOT NULL,
	last_used_at INTEGER,
	expires_at INTEGER,
	revoked_at INTEGER
) STRICT;

CREATE INDEX api_tokens_created_by ON api_tokens (created_by);
CREATE INDEX api_tokens_expires_at ON api_tokens (expires_at);
CREATE INDEX api_tokens_revoked_at ON api_tokens (revoked_at);
