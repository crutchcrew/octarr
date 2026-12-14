import { afterEach, describe, expect, it, setSystemTime } from 'bun:test'

import { createTestDatabase } from '#/server/db/testing'

import {
	createSession,
	deleteExpiredSessions,
	resolveSession,
	revokeOtherSessions,
	revokeSession,
	SESSION_TTL_SECONDS,
} from './sessions'
import { createUser } from './users'

const START = new Date('2026-12-01T00:00:00Z')

function setUp() {
	setSystemTime(START)

	const db = createTestDatabase()

	return { db, user: createUser(db, { username: 'alex', passwordHash: null, role: 'admin' }) }
}

function after(seconds: number): void {
	setSystemTime(new Date(START.getTime() + seconds * 1000))
}

describe('sessions', () => {
	afterEach(() => {
		setSystemTime()
	})

	it('resolves the token it handed out to the user', () => {
		const { db, user } = setUp()
		const token = createSession(db, user.id, 'Test Browser')

		expect(resolveSession(db, token)?.user).toEqual(user)
	})

	it('stores a hash, never the token itself', () => {
		const { db, user } = setUp()
		const token = createSession(db, user.id, null)

		const stored = db.query<{ token_hash: string }, []>('SELECT token_hash FROM sessions').get()

		expect(stored?.token_hash).not.toBe(token)
		expect(stored?.token_hash).toMatch(/^[\da-f]{64}$/u)
	})

	it('resolves nothing for an unknown token', () => {
		const { db } = setUp()

		expect(resolveSession(db, 'not-a-token')).toBeNull()
	})

	it('ends a session that was not used for the whole lifetime', () => {
		const { db, user } = setUp()
		const token = createSession(db, user.id, null)

		after(SESSION_TTL_SECONDS)

		expect(resolveSession(db, token)).toBeNull()
		expect(deleteExpiredSessions(db)).toBe(1)
	})

	it('extends a session in use, at most once an hour', () => {
		const { db, user } = setUp()
		const token = createSession(db, user.id, null)

		after(60)

		expect(resolveSession(db, token)?.extended).toBe(false)

		after(2 * 60 * 60)

		expect(resolveSession(db, token)?.extended).toBe(true)

		// Past the original expiry, and still alive because of the extension
		after(SESSION_TTL_SECONDS + 60 * 60)

		expect(resolveSession(db, token)).not.toBeNull()
	})

	it('revokes one session and leaves the others', () => {
		const { db, user } = setUp()
		const first = createSession(db, user.id, null)
		const second = createSession(db, user.id, null)

		revokeSession(db, resolveSession(db, first)?.id ?? '')

		expect(resolveSession(db, first)).toBeNull()
		expect(resolveSession(db, second)).not.toBeNull()
	})

	it('revokes every session of the user but the one kept', () => {
		const { db, user } = setUp()
		const kept = createSession(db, user.id, null)
		const other = createSession(db, user.id, null)

		expect(revokeOtherSessions(db, user.id, resolveSession(db, kept)?.id ?? '')).toBe(1)
		expect(resolveSession(db, kept)).not.toBeNull()
		expect(resolveSession(db, other)).toBeNull()
	})

	it('ends the sessions of a deleted user', () => {
		const { db, user } = setUp()
		const token = createSession(db, user.id, null)

		db.query('DELETE FROM users WHERE id = ?').run(user.id)

		expect(resolveSession(db, token)).toBeNull()
	})
})
