import { describe, expect, it } from 'bun:test'

import { cameThroughEngine, ENGINE_HEADER } from './engine'

const SECRET = '5f2d0c4be1a94b7d8c3e6f1a2b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e'

function request(headers: Record<string, string> = {}): Request {
	return new Request('http://localhost/healthz', { headers })
}

describe('engine secret', () => {
	it('lets every request through when the app runs without the engine', () => {
		expect(cameThroughEngine(request())).toBe(true)
		expect(cameThroughEngine(request({ [ENGINE_HEADER]: 'anything' }))).toBe(true)
	})

	it('lets a request through that carries the secret', () => {
		expect(cameThroughEngine(request({ [ENGINE_HEADER]: SECRET }), SECRET)).toBe(true)
		expect(cameThroughEngine(request({ 'x-octarr-engine': SECRET }), SECRET)).toBe(true)
	})

	it('refuses a request without the header', () => {
		expect(cameThroughEngine(request(), SECRET)).toBe(false)
		expect(cameThroughEngine(request({ Authorization: `Bearer ${SECRET}` }), SECRET)).toBe(false)
	})

	it('refuses a wrong secret, whatever its length', () => {
		const wrongEnd = `${SECRET.slice(0, -1)}0`

		for (const sent of ['', 'guess', wrongEnd, SECRET.slice(0, -1), `${SECRET}0`, ` ${SECRET}x`]) {
			expect(cameThroughEngine(request({ [ENGINE_HEADER]: sent }), SECRET)).toBe(false)
		}
	})

	it('compares the whole value, not a part of it', () => {
		const twice = `${SECRET}, ${SECRET}`
		const shouted = SECRET.toUpperCase()

		expect(cameThroughEngine(request({ [ENGINE_HEADER]: twice }), SECRET)).toBe(false)
		expect(cameThroughEngine(request({ [ENGINE_HEADER]: shouted }), SECRET)).toBe(false)
	})
})
