import { Database } from 'bun:sqlite'
import { mkdirSync } from 'node:fs'
import { basename, dirname } from 'node:path'

import { config } from '#/server/config'

import { migrate, type Migration } from './migrate'

// The SQL files are bundled into the server build, so the running app needs no source tree
const files = import.meta.glob<string>('./migrations/*.sql', {
	query: '?raw',
	import: 'default',
	eager: true,
})

const migrations = Object.entries(files).map<Migration>(([path, sql]) => ({
	name: basename(path),
	sql,
}))

mkdirSync(dirname(config.databasePath), { recursive: true })

export const db = new Database(config.databasePath, { create: true, strict: true })

// Wait up to 5 s for a write lock before failing with SQLITE_BUSY
db.run('PRAGMA busy_timeout = 5000')

// WAL: readers never block the writer, and the writer doesn't block readers
db.run('PRAGMA journal_mode = WAL')

// Safe with WAL: a power loss can roll back the last transaction but can't corrupt the file
db.run('PRAGMA synchronous = NORMAL')

db.run('PRAGMA foreign_keys = ON')

migrate(db, migrations)
