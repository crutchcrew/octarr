import { afterEach, describe, expect, it, jest } from 'bun:test'

import { createRevealStore, revealOwner } from './reveal'

describe('a secret shown once', () => {
	afterEach(() => {
		jest.useRealTimers()
	})

	it('comes out once, for the session that put it there', () => {
		const store = createRevealStore()
		const key = store.put('alex', 'oct_secret')

		const stranger = store.take('sam', key)
		const first = store.take('alex', key)
		const again = store.take('alex', key)

		expect(stranger).toBeUndefined()
		expect(first).toBe('oct_secret')
		expect(again).toBeUndefined()
	})

	it('is gone once its time is up, though nobody asks', () => {
		jest.useFakeTimers()

		// A clock that never moves: only the drop at the end of its time can take it out
		const store = createRevealStore({ now: () => 0, keptFor: 1000 })
		const early = store.put('alex', 'early')
		const late = store.put('alex', 'late')

		jest.advanceTimersByTime(999)

		const inTime = store.take('alex', early)

		jest.advanceTimersByTime(1)

		expect(inTime).toBe('early')
		expect(store.take('alex', late)).toBeUndefined()
	})

	it('is not given out past its time, should its drop be late', () => {
		let now = 0
		const store = createRevealStore({ now: () => now, keptFor: 1000 })
		const key = store.put('alex', 'late')

		now = 1000

		expect(store.take('alex', key)).toBeUndefined()
	})

	it('keeps at most so many, dropping the oldest', () => {
		const store = createRevealStore({ mostKept: 2 })
		const first = store.put('alex', 'first')
		const second = store.put('alex', 'second')
		const third = store.put('alex', 'third')

		expect(store.take('alex', first)).toBeUndefined()
		expect(store.take('alex', second)).toBe('second')
		expect(store.take('alex', third)).toBe('third')
	})

	it('gives every secret a key of its own that no one can guess', () => {
		const store = createRevealStore()
		const keys = new Set(Array.from({ length: 50 }, () => store.put('alex', 'secret')))

		expect(keys.size).toBe(50)

		for (const key of keys) {
			expect(key).toMatch(/^[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}$/u)
		}
	})

	it('belongs to a user in one session, and never says the cookie', () => {
		const owner = revealOwner('user-1', 'cookie-value')

		expect(owner).toBe(revealOwner('user-1', 'cookie-value'))
		expect(owner).not.toBe(revealOwner('user-1', 'another-cookie'))
		expect(owner).not.toBe(revealOwner('user-2', 'cookie-value'))
		expect(owner).not.toContain('cookie-value')
	})
})
