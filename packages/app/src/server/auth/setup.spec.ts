import { describe, expect, it } from 'bun:test'

import { createSetupCode, matchesSetupCode } from './setup'

describe('setup code', () => {
	it('uses the configured code when there is one', () => {
		expect(createSetupCode('from-the-environment')).toBe('from-the-environment')
	})

	it('makes up a different code each time otherwise', () => {
		const first = createSetupCode()

		expect(first).toMatch(/^[\w-]{12}$/u)
		expect(createSetupCode()).not.toBe(first)
	})

	it('matches only the same code, ignoring spaces around what was typed', () => {
		expect(matchesSetupCode('abc-123', ' abc-123\n')).toBe(true)
		expect(matchesSetupCode('abc-123', 'abc-124')).toBe(false)
		expect(matchesSetupCode('abc-123', '')).toBe(false)
	})
})
