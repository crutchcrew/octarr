import { describe, expect, it } from 'bun:test'

import { isSameOrigin, isSecure } from './origin'

const ORIGIN = 'https://octarr.example'

/** A post as the adapter hands it over: its URL says localhost, its Host header says what the browser asked for. */
function post(headers: Record<string, string>): Request {
	return new Request('http://localhost/logout', {
		method: 'POST',
		headers: { Host: 'octarr.example', ...headers },
	})
}

describe('origin check', () => {
	it('lets safe methods through without any header', () => {
		expect(isSameOrigin(new Request('http://localhost/'))).toBe(true)
	})

	it('accepts a post whose origin names the host it was sent to, over either scheme', () => {
		expect(isSameOrigin(post({ Origin: 'https://octarr.example' }))).toBe(true)
		expect(isSameOrigin(post({ Origin: 'http://octarr.example' }))).toBe(true)
	})

	it('refuses a post from another host, another port, a null origin or a lookalike', () => {
		const hostile = [
			'https://evil.example',
			'https://octarr.example:8443',
			'null',
			'https://octarr.example.evil.example',
		]

		for (const origin of hostile) {
			expect(isSameOrigin(post({ Origin: origin }))).toBe(false)
		}
	})

	it('compares the whole origin when one is configured', () => {
		expect(isSameOrigin(post({ Origin: ORIGIN }), ORIGIN)).toBe(true)
		expect(isSameOrigin(post({ Origin: 'http://octarr.example' }), ORIGIN)).toBe(false)
		expect(isSameOrigin(post({ Origin: ORIGIN, Host: 'internal:7575' }), ORIGIN)).toBe(true)
	})

	it('refuses a post that says nothing about where it came from', () => {
		expect(isSameOrigin(post({}))).toBe(false)
	})

	it('falls back to Sec-Fetch-Site only when there is no Origin', () => {
		expect(isSameOrigin(post({ 'Sec-Fetch-Site': 'same-origin' }))).toBe(true)
		expect(isSameOrigin(post({ 'Sec-Fetch-Site': 'cross-site' }))).toBe(false)

		const both = post({ Origin: 'https://evil.example', 'Sec-Fetch-Site': 'same-origin' })

		expect(isSameOrigin(both)).toBe(false)
	})

	it('reads HTTPS from the configured origin first, then from the proxy header', () => {
		expect(isSecure(post({}), ORIGIN)).toBe(true)
		expect(isSecure(post({ 'X-Forwarded-Proto': 'https' }), 'http://octarr.lan')).toBe(false)
		expect(isSecure(post({ 'X-Forwarded-Proto': 'https' }))).toBe(true)
		expect(isSecure(post({}))).toBe(false)
	})
})
