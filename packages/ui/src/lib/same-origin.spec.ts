import { afterEach, describe, expect, it } from 'bun:test'

import { sameOrigin } from './same-origin'

describe('same origin', () => {
	afterEach(() => {
		document.head.replaceChildren()
	})

	it('reads a path as an address on the page’s origin', () => {
		const url = sameOrigin('/api/v1/events')

		expect(url?.href).toBe('http://octarr.test/api/v1/events')
	})

	it.each([
		['on another host', 'https://elsewhere.test/api/v1/events'],
		['on another port', 'http://octarr.test:8080/events'],
		['with another scheme', 'https://octarr.test/events'],
		['with no host at all', '//elsewhere.test/events'],
		['that carries a user name', 'http://someone@octarr.test/events'],
		['that carries a password', 'http://someone:secret@octarr.test/events'],
		['that is code', ['java', 'script:theirs()'].join('')],
		['that is a document of its own', 'data:text/html,<p>Theirs</p>'],
		['that is no address', 'http://'],
	])('refuses an address %s', (_what, address) => {
		const url = sameOrigin(address)

		expect(url).toBeUndefined()
	})

	it('reads against the page’s address, whatever a base element says', () => {
		document.head.innerHTML = '<base href="https://elsewhere.test/">'

		const url = sameOrigin('/api/v1/events')

		expect(url?.href).toBe('http://octarr.test/api/v1/events')
	})
})
