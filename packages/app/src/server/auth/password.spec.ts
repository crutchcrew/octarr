import { describe, expect, it } from 'bun:test'

import {
	hashPassword,
	PASSWORD_MAX_LENGTH,
	PASSWORD_MIN_LENGTH,
	passwordProblem,
	verifyPassword,
} from './password'

describe('passwords', () => {
	it('accepts a password of the minimum length and refuses a shorter one', () => {
		expect(passwordProblem('a'.repeat(PASSWORD_MIN_LENGTH))).toBeNull()
		expect(passwordProblem('a'.repeat(PASSWORD_MIN_LENGTH - 1))).toContain('at least')
	})

	it('refuses a password too long to hash cheaply', () => {
		expect(passwordProblem('a'.repeat(PASSWORD_MAX_LENGTH + 1))).toContain('at most')
	})

	it('hashes with argon2id and verifies only the same password', async () => {
		const hash = await hashPassword('correct horse battery')

		expect(hash).toStartWith('$argon2id$')
		expect(await verifyPassword('correct horse battery', hash)).toBe(true)
		expect(await verifyPassword('correct horse batterz', hash)).toBe(false)
	})

	it('never matches when there is no hash', async () => {
		expect(await verifyPassword('anything at all', null)).toBe(false)
	})

	it('refuses an oversized password without hashing it', async () => {
		const hash = await hashPassword('correct horse battery')

		expect(await verifyPassword('a'.repeat(PASSWORD_MAX_LENGTH + 1), hash)).toBe(false)
	})
})
