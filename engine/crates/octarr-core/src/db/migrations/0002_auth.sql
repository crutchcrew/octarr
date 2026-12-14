-- Accounts and what signs them in. Every time is an integer: Unix milliseconds, UTC.

-- A user without a password hash signs in some other way (a passkey).
CREATE TABLE users (
	id TEXT NOT NULL PRIMARY KEY,
	username TEXT NOT NULL UNIQUE COLLATE NOCASE,
	password_hash TEXT,
	role TEXT NOT NULL CHECK (role IN ('admin', 'viewer')),
	created_at INTEGER NOT NULL
) STRICT;

-- Browser sessions. The cookie holds a random token; only its SHA-256 is stored, so a copy of the
-- database opens no session.
CREATE TABLE sessions (
	token_hash TEXT NOT NULL PRIMARY KEY,
	user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
	created_at INTEGER NOT NULL,
	last_seen_at INTEGER NOT NULL,
	expires_at INTEGER NOT NULL,
	user_agent TEXT
) STRICT;

CREATE INDEX sessions_user_id ON sessions (user_id);
CREATE INDEX sessions_expires_at ON sessions (expires_at);

-- Passkeys (WebAuthn credentials). The id is the one the authenticator made up, in base64url, and
-- the credential is the public key with what the WebAuthn library keeps beside it, as that library
-- writes it. A counter of 0 means the authenticator doesn't count.
CREATE TABLE passkeys (
	id TEXT NOT NULL PRIMARY KEY,
	user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
	credential TEXT NOT NULL,
	counter INTEGER NOT NULL,
	-- How a browser can reach the authenticator (`internal`, `hybrid`, `usb`…), comma-separated
	transports TEXT NOT NULL,
	-- The backup flags: whether the passkey may be synced to other devices, and whether it is
	backup_eligible INTEGER NOT NULL CHECK (backup_eligible IN (0, 1)),
	backed_up INTEGER NOT NULL CHECK (backed_up IN (0, 1)),
	name TEXT NOT NULL,
	created_at INTEGER NOT NULL,
	last_used_at INTEGER
) STRICT;

CREATE INDEX passkeys_user_id ON passkeys (user_id);

-- Challenges waiting for an authenticator's answer. The id travels in a cookie, so only the browser
-- that asked can answer, and a row is deleted the moment it is looked up: one answer per challenge.
-- The state is what the WebAuthn library needs to check the answer, the challenge among it. Adding
-- a passkey also names the session that asked.
CREATE TABLE passkey_challenges (
	id TEXT NOT NULL PRIMARY KEY,
	purpose TEXT NOT NULL CHECK (purpose IN ('registration', 'authentication')),
	state TEXT NOT NULL,
	session_id TEXT REFERENCES sessions (token_hash) ON DELETE CASCADE,
	expires_at INTEGER NOT NULL
) STRICT;

CREATE INDEX passkey_challenges_session_id ON passkey_challenges (session_id);
CREATE INDEX passkey_challenges_expires_at ON passkey_challenges (expires_at);
