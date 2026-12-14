import type { Database } from 'bun:sqlite'
import { afterEach, describe, expect, it, setSystemTime } from 'bun:test'

import { createTestDatabase } from '#/server/db/testing'

import {
	addPasskey,
	findPasskey,
	listPasskeys,
	MAX_PASSKEYS,
	PASSKEY_NAME_MAX_LENGTH,
	passkeyName,
	recordPasskeyUse,
	removePasskey,
	type NewPasskey,
} from './passkeys'
import { createSession, resolveSession, revokeSession } from './sessions'
import { createUser } from './users'

const START = new Date('2026-12-01T00:00:00Z')

const ADDED = START.getTime() / 1000

function setUp() {
	setSystemTime(START)

	const db = createTestDatabase()

	return { db, user: createUser(db, { username: 'alex', passwordHash: null, role: 'admin' }) }
}

function passkey(userId: string, id: string): NewPasskey {
	return {
		id,
		userId,
		publicKey: new Uint8Array([1, 2, 3]),
		counter: 0,
		transports: ['internal', 'hybrid'],
		backupEligible: true,
		backedUp: true,
		name: 'MacBook',
	}
}

function ids(db: Database, userId: string): string[] {
	return listPasskeys(db, userId).map((one) => one.id)
}

describe('passkeys', () => {
	afterEach(() => {
		setSystemTime()
	})

	it('stores a passkey and reads it back as it was', () => {
		const { db, user } = setUp()

		expect(addPasskey(db, passkey(user.id, 'first'))).toBe('added')
		expect(findPasskey(db, 'first')).toEqual({
			id: 'first',
			userId: user.id,
			publicKey: new Uint8Array([1, 2, 3]),
			counter: 0,
			transports: ['internal', 'hybrid'],
			backedUp: true,
			name: 'MacBook',
			createdAt: ADDED,
			lastUsedAt: null,
		})
		expect(findPasskey(db, 'unknown')).toBeNull()
	})

	it('reads no transports from a passkey stored without any', () => {
		const { db, user } = setUp()

		addPasskey(db, { ...passkey(user.id, 'first'), transports: [] })

		expect(findPasskey(db, 'first')?.transports).toEqual([])
	})

	it('lists only the passkeys of the user, oldest first', () => {
		const { db, user } = setUp()
		const other = createUser(db, { username: 'sam', passwordHash: null, role: 'viewer' })

		addPasskey(db, passkey(user.id, 'older'))
		addPasskey(db, passkey(other.id, 'theirs'))
		setSystemTime(new Date(START.getTime() + 1000))
		addPasskey(db, passkey(user.id, 'newer'))

		expect(ids(db, user.id)).toEqual(['older', 'newer'])
	})

	it('refuses a credential that is already stored, whoever has it', () => {
		const { db, user } = setUp()
		const other = createUser(db, { username: 'sam', passwordHash: null, role: 'viewer' })

		addPasskey(db, passkey(user.id, 'first'))

		expect(addPasskey(db, passkey(other.id, 'first'))).toBe('taken')
		expect(addPasskey(db, passkey(user.id, 'first'))).toBe('taken')
		expect(findPasskey(db, 'first')?.userId).toBe(user.id)
	})

	it('stops at the most passkeys one user may have, and counts each user apart', () => {
		const { db, user } = setUp()
		const other = createUser(db, { username: 'sam', passwordHash: null, role: 'viewer' })

		for (let count = 0; count < MAX_PASSKEYS; count += 1) {
			addPasskey(db, passkey(user.id, `passkey-${count}`))
		}

		expect(addPasskey(db, passkey(user.id, 'one-too-many'))).toBe('full')
		expect(addPasskey(db, passkey(other.id, 'theirs'))).toBe('added')
		expect(ids(db, user.id)).toHaveLength(MAX_PASSKEYS)
	})

	it('records a use only while the counter is the one the sign-in was checked against', () => {
		const { db, user } = setUp()

		addPasskey(db, passkey(user.id, 'first'))
		setSystemTime(new Date(START.getTime() + 60_000))

		expect(
			recordPasskeyUse(db, 'first', { userId: user.id, from: 0, to: 5, backedUp: false }),
		).toBe(true)
		expect(recordPasskeyUse(db, 'first', { userId: user.id, from: 0, to: 3, backedUp: true })).toBe(
			false,
		)
		expect(findPasskey(db, 'first')).toMatchObject({
			counter: 5,
			backedUp: false,
			lastUsedAt: ADDED + 60,
		})
	})

	it('records nothing under another owner than the one the sign-in was checked for', () => {
		const { db, user } = setUp()
		const other = createUser(db, { username: 'sam', passwordHash: null, role: 'viewer' })

		addPasskey(db, passkey(user.id, 'first'))

		const use = { userId: other.id, from: 0, to: 5, backedUp: false }

		expect(recordPasskeyUse(db, 'first', use)).toBe(false)
		expect(findPasskey(db, 'first')).toMatchObject({ counter: 0 })
	})

	it('stores a passkey for a session only while that session is open', () => {
		const { db, user } = setUp()
		const other = createUser(db, { username: 'sam', passwordHash: null, role: 'viewer' })
		const token = createSession(db, user.id, null)
		const sessionId = resolveSession(db, token)?.id ?? ''

		expect(addPasskey(db, { ...passkey(other.id, 'theirs'), sessionId })).toBe('signed-out')
		expect(addPasskey(db, { ...passkey(user.id, 'first'), sessionId })).toBe('added')

		revokeSession(db, sessionId)

		expect(addPasskey(db, { ...passkey(user.id, 'second'), sessionId })).toBe('signed-out')
		expect(ids(db, user.id)).toEqual(['first'])
	})

	it('records nothing for a passkey that was removed meanwhile', () => {
		const { db, user } = setUp()

		addPasskey(db, passkey(user.id, 'first'))
		removePasskey(db, user.id, 'first')

		expect(recordPasskeyUse(db, 'first', { userId: user.id, from: 0, to: 0, backedUp: true })).toBe(
			false,
		)
	})

	it("removes a user's own passkey and nobody else's", () => {
		const { db, user } = setUp()
		const other = createUser(db, { username: 'sam', passwordHash: null, role: 'viewer' })

		addPasskey(db, passkey(user.id, 'first'))

		expect(removePasskey(db, other.id, 'first')).toBe(false)
		expect(ids(db, user.id)).toEqual(['first'])
		expect(removePasskey(db, user.id, 'first')).toBe(true)
		expect(removePasskey(db, user.id, 'first')).toBe(false)
		expect(ids(db, user.id)).toEqual([])
	})

	it('removes the passkeys of a deleted user', () => {
		const { db, user } = setUp()

		addPasskey(db, passkey(user.id, 'first'))
		db.query('DELETE FROM users WHERE id = ?').run(user.id)

		expect(findPasskey(db, 'first')).toBeNull()
	})

	it('tidies the name that was typed, and has one for when nothing was', () => {
		expect(passkeyName('  Work\n  laptop ')).toBe('Work laptop')
		expect(passkeyName('   ')).toBe('Passkey')
		expect(passkeyName('a'.repeat(PASSKEY_NAME_MAX_LENGTH + 10))).toHaveLength(
			PASSKEY_NAME_MAX_LENGTH,
		)
	})
})
