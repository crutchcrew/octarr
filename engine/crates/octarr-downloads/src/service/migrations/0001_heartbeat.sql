-- One row: when the heartbeat job last ran and how many times it has
CREATE TABLE downloads_heartbeat (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	beat_at INTEGER NOT NULL,
	beats INTEGER NOT NULL
) STRICT;
