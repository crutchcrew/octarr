import { describe, expect, it } from 'bun:test'

import { relyingParty } from './relying-party'

/** A request as the adapter hands it over: its URL says localhost, its Host header says what the browser asked for. */
function request(headers: Record<string, string>): Request {
	return new Request('http://localhost/api/passkeys/authentication/options', {
		method: 'POST',
		headers,
	})
}

describe('relying party', () => {
	it('is the configured origin when there is one, whatever the request says', () => {
		const behindProxy = request({ Host: 'internal:7575', 'X-Forwarded-Proto': 'http' })

		expect(relyingParty(behindProxy, 'https://octarr.example')).toEqual({
			id: 'octarr.example',
			origin: 'https://octarr.example',
		})
		expect(relyingParty(request({}), 'http://octarr.lan:7575')).toEqual({
			id: 'octarr.lan',
			origin: 'http://octarr.lan:7575',
		})
	})

	it('is otherwise the host the browser asked for, never the one in the request URL', () => {
		expect(relyingParty(request({ Host: 'octarr.lan:7575' }))).toEqual({
			id: 'octarr.lan',
			origin: 'http://octarr.lan:7575',
		})
	})

	it('takes HTTPS from the proxy header', () => {
		expect(relyingParty(request({ Host: 'octarr.example', 'X-Forwarded-Proto': 'https' }))).toEqual(
			{ id: 'octarr.example', origin: 'https://octarr.example' },
		)
	})

	it('writes the origin the way a browser does', () => {
		expect(relyingParty(request({ Host: 'Octarr.LAN:80' }))).toEqual({
			id: 'octarr.lan',
			origin: 'http://octarr.lan',
		})
	})

	it('is nothing for a request that names no usable host', () => {
		expect(relyingParty(request({}))).toBeNull()
		expect(relyingParty(request({ Host: 'not a host' }))).toBeNull()
	})
})
