import type { Database } from 'bun:sqlite'
import { afterEach, describe, expect, it, setSystemTime } from 'bun:test'

import { createTestDatabase } from '#/server/db/testing'

import {
	CHALLENGE_TTL_SECONDS,
	createChallenge,
	deleteExpiredChallenges,
	MAX_CHALLENGES,
	takeChallenge,
} from './challenges'
import { createSession, resolveSession, revokeSession } from './sessions'
import { createUser } from './users'

const START = new Date('2026-12-01T00:00:00Z')

const SIGN_IN = { purpose: 'authentication', sessionId: null } as const

function setUp(): Database {
	setSystemTime(START)

	return createTestDatabase()
}

function after(seconds: number): void {
	setSystemTime(new Date(START.getTime() + seconds * 1000))
}

/** Opens a session and returns its id, the way a registration challenge names it. */
function openSession(db: Database, username: string): string {
	const user = createUser(db, { username, passwordHash: null, role: 'admin' })

	return resolveSession(db, createSession(db, user.id, null))?.id ?? ''
}

function pending(db: Database): number {
	return (
		db.query<{ count: number }, []>('SELECT count(*) AS count FROM passkey_challenges').get()
			?.count ?? 0
	)
}

describe('passkey challenges', () => {
	afterEach(() => {
		setSystemTime()
	})

	it('hands the challenge back to the id it gave out, once', () => {
		const db = setUp()
		const id = createChallenge(db, { ...SIGN_IN, challenge: 'abc' })

		expect(takeChallenge(db, id, SIGN_IN)).toBe('abc')
		expect(takeChallenge(db, id, SIGN_IN)).toBeNull()
	})

	it('gives every challenge an id of its own that nobody could guess', () => {
		const db = setUp()
		const first = createChallenge(db, { ...SIGN_IN, challenge: 'abc' })
		const second = createChallenge(db, { ...SIGN_IN, challenge: 'abc' })

		expect(first).toMatch(/^[\w-]{43}$/u)
		expect(second).not.toBe(first)
		expect(takeChallenge(db, 'not-an-id', SIGN_IN)).toBeNull()
	})

	it('lets a challenge go unanswered for five minutes and no longer', () => {
		const db = setUp()
		const inTime = createChallenge(db, { ...SIGN_IN, challenge: 'abc' })
		const late = createChallenge(db, { ...SIGN_IN, challenge: 'def' })

		after(CHALLENGE_TTL_SECONDS - 1)

		expect(CHALLENGE_TTL_SECONDS).toBe(300)
		expect(takeChallenge(db, inTime, SIGN_IN)).toBe('abc')

		after(CHALLENGE_TTL_SECONDS)

		expect(takeChallenge(db, late, SIGN_IN)).toBeNull()
	})

	it('spends a challenge on a lookup for another purpose', () => {
		const db = setUp()
		const id = createChallenge(db, { ...SIGN_IN, challenge: 'abc' })

		expect(takeChallenge(db, id, { purpose: 'registration', sessionId: null })).toBeNull()
		expect(takeChallenge(db, id, SIGN_IN)).toBeNull()
	})

	it('hands a challenge for adding a passkey only to the session that asked', () => {
		const db = setUp()
		const mine = { purpose: 'registration', sessionId: openSession(db, 'alex') } as const
		const theirs = { purpose: 'registration', sessionId: openSession(db, 'sam') } as const

		const taken = createChallenge(db, { ...mine, challenge: 'abc' })
		const kept = createChallenge(db, { ...mine, challenge: 'def' })

		expect(takeChallenge(db, taken, theirs)).toBeNull()
		expect(takeChallenge(db, taken, mine)).toBeNull()
		expect(takeChallenge(db, kept, mine)).toBe('def')
	})

	it('forgets the challenges of a session that ended', () => {
		const db = setUp()
		const sessionId = openSession(db, 'alex')
		const id = createChallenge(db, { purpose: 'registration', sessionId, challenge: 'abc' })

		revokeSession(db, sessionId)

		expect(takeChallenge(db, id, { purpose: 'registration', sessionId })).toBeNull()
		expect(pending(db)).toBe(0)
	})

	it('keeps one challenge for adding a passkey per session, the newest', () => {
		const db = setUp()
		const sessionId = openSession(db, 'alex')
		const other = openSession(db, 'sam')
		const binding = { purpose: 'registration', sessionId } as const
		const theirs = createChallenge(db, { ...binding, sessionId: other, challenge: 'theirs' })
		const signIn = createChallenge(db, { ...SIGN_IN, challenge: 'sign-in' })
		const first = createChallenge(db, { ...binding, challenge: 'first' })
		const second = createChallenge(db, { ...binding, challenge: 'second' })

		expect(pending(db)).toBe(3)
		expect(takeChallenge(db, first, binding)).toBeNull()
		expect(takeChallenge(db, second, binding)).toBe('second')
		expect(takeChallenge(db, theirs, { ...binding, sessionId: other })).toBe('theirs')
		expect(takeChallenge(db, signIn, SIGN_IN)).toBe('sign-in')
	})

	it('sweeps the expired challenges out when a new one comes in', () => {
		const db = setUp()

		createChallenge(db, { ...SIGN_IN, challenge: 'abc' })
		createChallenge(db, { ...SIGN_IN, challenge: 'def' })

		after(CHALLENGE_TTL_SECONDS)

		const fresh = createChallenge(db, { ...SIGN_IN, challenge: 'ghi' })

		expect(pending(db)).toBe(1)
		expect(deleteExpiredChallenges(db)).toBe(0)
		expect(takeChallenge(db, fresh, SIGN_IN)).toBe('ghi')
	})

	it('drops the oldest sign-in challenges once it holds as many as it may, and no other kind', () => {
		const db = setUp()
		const sessionId = openSession(db, 'alex')
		const adding = createChallenge(db, { purpose: 'registration', sessionId, challenge: 'add' })
		const oldest = createChallenge(db, { ...SIGN_IN, challenge: 'oldest' })

		after(1)

		for (let count = 1; count < MAX_CHALLENGES; count += 1) {
			createChallenge(db, { ...SIGN_IN, challenge: 'flood' })
		}

		const newest = createChallenge(db, { ...SIGN_IN, challenge: 'newest' })

		expect(pending(db)).toBe(MAX_CHALLENGES + 1)
		expect(takeChallenge(db, oldest, SIGN_IN)).toBeNull()
		expect(takeChallenge(db, newest, SIGN_IN)).toBe('newest')
		expect(takeChallenge(db, adding, { purpose: 'registration', sessionId })).toBe('add')
	})
})
