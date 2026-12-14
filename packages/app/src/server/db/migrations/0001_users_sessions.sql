-- Accounts. A user without a password hash signs in some other way (a passkey).
CREATE TABLE users (
	id TEXT PRIMARY KEY,
	username TEXT NOT NULL UNIQUE COLLATE NOCASE,
	password_hash TEXT,
	role TEXT NOT NULL CHECK (role IN ('admin', 'viewer')),
	created_at INTEGER NOT NULL
) STRICT;

-- Browser sessions. The cookie holds a random token; only its SHA-256 is stored, so a copy of the
-- database opens no session. Times are Unix seconds.
CREATE TABLE sessions (
	token_hash TEXT PRIMARY KEY,
	user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
	created_at INTEGER NOT NULL,
	last_seen_at INTEGER NOT NULL,
	expires_at INTEGER NOT NULL,
	user_agent TEXT
) STRICT;

CREATE INDEX sessions_user_id ON sessions (user_id);
