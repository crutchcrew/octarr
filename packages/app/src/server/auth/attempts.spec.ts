import { describe, expect, it } from 'bun:test'

import { createAttemptLimiter, MAX_FAILURES, WINDOW_SECONDS } from './attempts'

function setUp() {
	let time = 1000

	return {
		limiter: createAttemptLimiter(() => time),
		advance: (seconds: number) => {
			time += seconds
		},
	}
}

describe('sign-in attempts', () => {
	it('allows attempts until the failures reach the limit', () => {
		const { limiter } = setUp()

		for (let count = 1; count < MAX_FAILURES; count += 1) {
			limiter.recordAttempt('alex', '10.0.0.1')

			expect(limiter.retryAfter('alex', '10.0.0.1')).toBe(0)
		}

		limiter.recordAttempt('alex', '10.0.0.1')

		expect(limiter.retryAfter('alex', '10.0.0.1')).toBe(WINDOW_SECONDS)
	})

	it('counts a username the same whatever its letter case', () => {
		const { limiter } = setUp()

		for (let count = 0; count < MAX_FAILURES; count += 1) {
			limiter.recordAttempt(count % 2 === 0 ? 'Alex' : 'ALEX', '10.0.0.1')
		}

		expect(limiter.retryAfter('alex', '10.0.0.1')).toBeGreaterThan(0)
	})

	it('keeps other usernames and other addresses apart', () => {
		const { limiter } = setUp()

		for (let count = 0; count < MAX_FAILURES; count += 1) {
			limiter.recordAttempt('alex', '10.0.0.1')
		}

		expect(limiter.retryAfter('sam', '10.0.0.1')).toBe(0)
		expect(limiter.retryAfter('alex', '10.0.0.2')).toBe(0)
	})

	it('allows attempts again once the oldest failure leaves the window', () => {
		const { limiter, advance } = setUp()

		for (let count = 0; count < MAX_FAILURES; count += 1) {
			limiter.recordAttempt('alex', '10.0.0.1')
			advance(10)
		}

		advance(WINDOW_SECONDS - 60)

		expect(limiter.retryAfter('alex', '10.0.0.1')).toBe(10)

		advance(10)

		expect(limiter.retryAfter('alex', '10.0.0.1')).toBe(0)
	})

	it('forgets the failures after a successful sign-in', () => {
		const { limiter } = setUp()

		for (let count = 0; count < MAX_FAILURES; count += 1) {
			limiter.recordAttempt('alex', '10.0.0.1')
		}

		limiter.recordSuccess('alex', '10.0.0.1')

		expect(limiter.retryAfter('alex', '10.0.0.1')).toBe(0)
	})
})
