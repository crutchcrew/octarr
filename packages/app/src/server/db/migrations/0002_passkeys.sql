-- Passkeys (WebAuthn credentials). The id is the one the authenticator made up, in base64url, and
-- the public key is the COSE key it sent. A counter of 0 means the authenticator doesn't count.
CREATE TABLE passkeys (
	id TEXT PRIMARY KEY,
	user_id TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
	public_key BLOB NOT NULL,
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
-- Adding a passkey also names the session that asked.
CREATE TABLE passkey_challenges (
	id TEXT PRIMARY KEY,
	purpose TEXT NOT NULL CHECK (purpose IN ('registration', 'authentication')),
	challenge TEXT NOT NULL,
	session_id TEXT REFERENCES sessions (token_hash) ON DELETE CASCADE,
	expires_at INTEGER NOT NULL
) STRICT;

CREATE INDEX passkey_challenges_session_id ON passkey_challenges (session_id);

CREATE INDEX passkey_challenges_expires_at ON passkey_challenges (expires_at);
