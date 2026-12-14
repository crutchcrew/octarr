import { describe, expect, it } from 'bun:test'

import { createTestDatabase } from '#/server/db/testing'

import {
	countUsers,
	createUser,
	findUserForSignIn,
	passwordHashOf,
	replacePasswordHash,
	usernameProblem,
} from './users'

describe('users', () => {
	it('counts none in a new database', () => {
		expect(countUsers(createTestDatabase())).toBe(0)
	})

	it('finds a user by username whatever the letter case', () => {
		const db = createTestDatabase()
		const user = createUser(db, { username: 'Alex', passwordHash: 'hash', role: 'admin' })

		expect(findUserForSignIn(db, 'alex')).toEqual({ user, passwordHash: 'hash' })
		expect(findUserForSignIn(db, 'someone')).toBeNull()
	})

	it('refuses a second user whose name differs only in case', () => {
		const db = createTestDatabase()

		createUser(db, { username: 'alex', passwordHash: null, role: 'admin' })

		expect(() => createUser(db, { username: 'ALEX', passwordHash: null, role: 'viewer' })).toThrow()
		expect(countUsers(db)).toBe(1)
	})

	it('replaces the password hash only while it is the one that was checked', () => {
		const db = createTestDatabase()
		const user = createUser(db, { username: 'alex', passwordHash: 'old', role: 'admin' })

		expect(replacePasswordHash(db, user.id, { from: 'old', to: 'new' })).toBe(true)
		expect(replacePasswordHash(db, user.id, { from: 'old', to: 'other' })).toBe(false)
		expect(passwordHashOf(db, user.id)).toBe('new')
	})

	it('accepts plain usernames and refuses the rest', () => {
		expect(usernameProblem('alex.may-1_')).toBeNull()

		for (const name of ['a', 'has space', 'semi;colon', 'a'.repeat(33), '']) {
			expect(usernameProblem(name)).not.toBeNull()
		}
	})
})
