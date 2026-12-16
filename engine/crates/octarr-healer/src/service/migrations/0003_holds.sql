-- The transfers the playbooks saw in the queues, and whether the Downloads service removed each.
-- A removed transfer keeps its items out of the healer's own searches until they are no longer
-- wanted, and a restart must not forget that
CREATE TABLE healer_holds (
	client TEXT NOT NULL,
	transfer_id TEXT NOT NULL,
	title TEXT,
	removed INTEGER NOT NULL CHECK (removed IN (0, 1)),
	PRIMARY KEY (client, transfer_id)
) STRICT;

-- The items each transfer was for, each with the arr it belongs to: two arrs can point at one
-- transfer, and each keeps its own items held
CREATE TABLE healer_held_items (
	client TEXT NOT NULL,
	transfer_id TEXT NOT NULL,
	app TEXT NOT NULL,
	item TEXT NOT NULL,
	PRIMARY KEY (client, transfer_id, app, item),
	FOREIGN KEY (client, transfer_id) REFERENCES healer_holds (client, transfer_id)
		ON DELETE CASCADE
) STRICT;
