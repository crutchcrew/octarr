import { Database } from 'bun:sqlite'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

import { migrate } from './migrate'

const directory = join(import.meta.dirname, 'migrations')

/** A fresh in-memory database with every migration applied, for specs. */
export function createTestDatabase(): Database {
	const db = new Database(':memory:', { strict: true })

	db.run('PRAGMA foreign_keys = ON')

	migrate(
		db,
		readdirSync(directory).map((name) => ({
			name,
			sql: readFileSync(join(directory, name), 'utf8'),
		})),
	)

	return db
}
