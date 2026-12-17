//! A database the healer made before its incidents had ids, brought up to date: every incident
//! is kept, under the row id it had, and an id once given is never given again.

use octarr_core::db::{DbError, MigrationSet, rusqlite};

use super::*;

/// The healer's migrations up to the one that made the incidents table without ids.
const BEFORE_IDS: MigrationSet = MigrationSet::new(ID, MIGRATIONS.migrations().split_at(2).0);

async fn incidents(db: &Database) -> Result<Vec<(i64, String, String)>, DbError> {
	db.read(|connection| {
		let mut statement =
			connection.prepare("SELECT id, key, body FROM healer_incidents ORDER BY id")?;
		let rows = statement
			.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
			.collect::<Result<Vec<_>, _>>()?;
		Ok::<_, DbError>(rows)
	})
	.await
}

#[tokio::test]
async fn incidents_of_an_older_database_keep_their_rows_and_ids_are_never_given_again()
-> Result<(), Box<dyn std::error::Error>> {
	let dir = Scratch::new("incident-ids")?;
	let db = Database::open(dir.0.join("octarr.db"), DbOptions::default()).await?;
	db.migrate(&[BEFORE_IDS]).await?;
	db.write(|tx| {
		for key in ["first", "second", "third"] {
			tx.execute(
				"INSERT INTO healer_incidents (key, cause, state, priority, items, scope, evidence,
					proposal, opened_at, since, last_seen_at, resolved_at, body)
				VALUES (?1, 'cause', 'open', 'p3', 1, '{}', '[]', '{}', 1, 1, 1, NULL, ?1)",
				[key],
			)?;
		}
		tx.execute("DELETE FROM healer_incidents WHERE key = 'second'", [])?;
		Ok::<_, DbError>(())
	})
	.await?;

	let applied = db.migrate(&[MIGRATIONS]).await?;
	let kept = incidents(&db).await?;
	db.write(|tx| {
		tx.execute("DELETE FROM healer_incidents WHERE key = 'third'", [])?;
		tx.execute(
			"INSERT INTO healer_incidents (key, cause, state, priority, items, scope, evidence,
				proposal, opened_at, since, last_seen_at, resolved_at, body)
			VALUES ('fourth', 'cause', 'open', 'p3', 1, '{}', '[]', '{}', 1, 1, 1, NULL, 'fourth')",
			[],
		)?;
		Ok::<_, DbError>(())
	})
	.await?;
	let after = incidents(&db).await?;
	let index: Option<String> = db
		.read(|connection| {
			Ok::<_, DbError>(rusqlite::OptionalExtension::optional(
				connection.query_row(
					"SELECT sql FROM sqlite_schema WHERE name = 'healer_incidents_open'",
					[],
					|row| row.get(0),
				),
			)?)
		})
		.await?;

	assert_eq!(
		applied
			.applied
			.iter()
			.map(|migration| (migration.owner.as_str(), migration.version))
			.collect::<Vec<_>>(),
		(3..=8).map(|version| (ID, version)).collect::<Vec<_>>()
	);
	assert_eq!(
		kept,
		[
			(1, "first".to_owned(), "first".to_owned()),
			(3, "third".to_owned(), "third".to_owned()),
		]
	);
	// The deleted third keeps its id: the next incident takes one past it
	assert_eq!(
		after
			.iter()
			.map(|(id, key, _)| (*id, key.as_str()))
			.collect::<Vec<_>>(),
		[(1, "first"), (4, "fourth")]
	);
	assert!(index.is_some_and(|sql| sql.contains("resolved_at")));
	db.close().await?;
	Ok(())
}

#[test]
fn an_applied_migration_keeps_the_text_databases_recorded() {
	use sha2::{Digest as _, Sha256};
	// The SHA-256 of 0002 as databases already made recorded it: a change to the text makes
	// them refuse to start, so a change goes in a migration of its own
	const OBSERVE: &str = "68f9162759e2bb469b842ab62e7b4827ff3643ea1ab210745b6dd72fb030dd12";
	let text = MIGRATIONS
		.migrations()
		.get(1)
		.map_or("", |migration| migration.sql());

	let digest =
		Sha256::digest(text.as_bytes())
			.iter()
			.fold(String::with_capacity(64), |mut hex, byte| {
				use std::fmt::Write as _;
				let _ = write!(hex, "{byte:02x}");
				hex
			});

	assert_eq!(digest, OBSERVE);
}
