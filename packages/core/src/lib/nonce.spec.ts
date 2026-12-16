import { describe, expect, it } from 'bun:test'

import { NONCE_HEADER, nonceOf } from './nonce'

function request(nonce?: string): Request {
	return new Request('http://octarr.example/', {
		headers: nonce === undefined ? {} : { [NONCE_HEADER]: nonce },
	})
}

describe('nonce', () => {
	it('reads the nonce the engine sent', () => {
		expect(nonceOf(request('q2F4tTk0bWM7vZK9eJpW0w=='))).toBe('q2F4tTk0bWM7vZK9eJpW0w==')
	})

	it('reads nothing that could break out of an attribute or a policy', () => {
		for (const sent of [
			'',
			'short',
			'q2F4tTk0bWM7vZK9eJpW0w=="',
			"q2F4tTk0bWM7vZK9eJpW0w' x",
			'a'.repeat(65),
		]) {
			expect(nonceOf(request(sent))).toBeNull()
		}

		expect(nonceOf(request())).toBeNull()
	})
})
