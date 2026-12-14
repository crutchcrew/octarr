import { Database } from 'bun:sqlite'
import { describe, expect, it } from 'bun:test'

import { migrate } from './migrate'

function tables(db: Database): string[] {
	return db
		.query<{ name: string }, []>(
			"SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name",
		)
		.all()
		.map((row) => row.name)
}

describe('migrate', () => {
	it('applies pending migrations in name order and records them', () => {
		const db = new Database(':memory:')

		const applied = migrate(db, [
			{ name: '0002_b.sql', sql: 'ALTER TABLE a ADD COLUMN b TEXT' },
			{ name: '0001_a.sql', sql: 'CREATE TABLE a (id INTEGER)' },
		])

		expect(applied).toEqual(['0001_a.sql', '0002_b.sql'])
		expect(tables(db)).toEqual(['a', 'schema_migrations'])
	})

	it('skips what the database has already seen', () => {
		const db = new Database(':memory:')
		const first = { name: '0001_a.sql', sql: 'CREATE TABLE a (id INTEGER)' }

		migrate(db, [first])

		const applied = migrate(db, [first, { name: '0002_b.sql', sql: 'CREATE TABLE b (id INTEGER)' }])

		expect(applied).toEqual(['0002_b.sql'])
	})

	it('leaves the database as it was when a migration fails', () => {
		const db = new Database(':memory:')

		const broken = {
			name: '0001_broken.sql',
			sql: 'CREATE TABLE a (id INTEGER); CREATE TABLE a (id INTEGER)',
		}

		expect(() => migrate(db, [broken])).toThrow()
		expect(tables(db)).toEqual(['schema_migrations'])
		expect(migrate(db, [])).toEqual([])
	})
})
