import type { Database } from 'bun:sqlite'

export interface Migration {
	/** The file name, which also orders the migrations. */
	name: string
	sql: string
}

/**
 * Applies the migrations that the database has not seen, in name order, each in its own transaction,
 * and returns their names. A migration that fails leaves the database as it was before it.
 */
export function migrate(db: Database, migrations: Migration[]): string[] {
	db.run(
		'CREATE TABLE IF NOT EXISTS schema_migrations (name TEXT PRIMARY KEY, applied_at INTEGER NOT NULL) STRICT',
	)

	const isApplied = db.query<{ name: string }, [string]>(
		'SELECT name FROM schema_migrations WHERE name = ?',
	)

	const record = db.query('INSERT INTO schema_migrations (name, applied_at) VALUES (?, ?)')
	const applied: string[] = []

	for (const migration of migrations.toSorted((a, b) => a.name.localeCompare(b.name))) {
		// Checked under the write lock, so two processes starting together don't both run it
		const ran = db
			.transaction(() => {
				if (isApplied.get(migration.name)) {
					return false
				}

				db.run(migration.sql)
				record.run(migration.name, Math.floor(Date.now() / 1000))

				return true
			})
			.immediate()

		if (ran) {
			applied.push(migration.name)
		}
	}

	return applied
}
