import { describe, expect, it } from 'bun:test'

import { FRAGMENT_HEADER, isFragment, markFragmentResponse, signedOut } from './fragment'

function request(headers: Record<string, string> = {}): Request {
	return new Request('http://localhost/account/events', { headers })
}

describe('a fragment', () => {
	it('is a request that carries the header with the value 1', () => {
		expect(isFragment(request({ [FRAGMENT_HEADER]: '1' }))).toBe(true)
		expect(isFragment(request({ 'oc-fragment': '1' }))).toBe(true)
	})

	it('is no other request', () => {
		expect(isFragment(request())).toBe(false)

		for (const sent of ['', '0', 'true', 'yes', '1, 1']) {
			expect(isFragment(request({ [FRAGMENT_HEADER]: sent }))).toBe(false)
		}
	})

	it('is never kept, and the whole page says it differs by the header', () => {
		const fragment = new Headers({ 'Cache-Control': 'public, max-age=60', Vary: 'Accept' })
		const page = new Headers()

		markFragmentResponse(request({ [FRAGMENT_HEADER]: '1' }), fragment)
		markFragmentResponse(request(), page)

		expect(fragment.get('Cache-Control')).toBe('private, no-store')
		expect(fragment.get('Vary')).toBe('Accept, Oc-Fragment')
		expect(page.get('Cache-Control')).toBeNull()
		expect(page.get('Vary')).toBe('Oc-Fragment')
	})

	it('is told the session ended with an empty 401, where a page goes back to sign in', async () => {
		const fragment = signedOut(request({ [FRAGMENT_HEADER]: '1' }))
		const page = signedOut(request())

		expect(fragment.status).toBe(401)
		expect(fragment.headers.get('Location')).toBeNull()
		expect(fragment.headers.get('Cache-Control')).toBe('private, no-store')
		expect(await fragment.text()).toBe('')
		expect(page.status).toBe(303)
		expect(page.headers.get('Location')).toBe('/login')
	})
})
