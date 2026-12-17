-- The apps added on the Apps page, beside those the config directory declares. A credential is
-- sealed under a key that is never in this file (config::vault), so a copy of the database still
-- opens no app. Every time is an integer: Unix milliseconds, UTC.
CREATE TABLE saved_apps (
	-- Unique among the saved apps here, and among the apps of the files when they are read
	name TEXT NOT NULL PRIMARY KEY,
	kind TEXT NOT NULL,
	url TEXT NOT NULL,
	-- What the app is signed in with, sealed for this name, kind and url. NULL: no credential
	credential TEXT,
	-- The admin who saved it last, while their account is there
	updated_by TEXT REFERENCES users (id) ON DELETE SET NULL,
	updated_at INTEGER NOT NULL
) STRICT;
