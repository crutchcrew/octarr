import { describe, expect, it } from 'bun:test'

import { createRevealStore, revealOwner } from './reveal'

describe('a secret shown once', () => {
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

	it('is gone once its time is up', () => {
		let now = 0
		const store = createRevealStore({ now: () => now, keptFor: 1000 })
		const late = store.put('alex', 'late')
		const pruned = store.put('alex', 'pruned')

		now = 1000

		const taken = store.take('alex', late)

		// Putting one more drops what ran out, unasked: with the clock turned back, it is not
		// there to come out
		store.put('alex', 'next')
		now = 0

		expect(taken).toBeUndefined()
		expect(store.take('alex', pruned)).toBeUndefined()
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
