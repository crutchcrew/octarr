import { describe, expect, it } from 'bun:test'

import {
	formatBytes,
	formatEta,
	formatLimit,
	formatPercent,
	formatRate,
	formatRatio,
	listHref,
	listQuery,
	transferHref,
	transferRoute,
	transferTopic,
	watchStream,
} from './format'

describe('downloads format', () => {
	it('writes sizes and rates in decimal units', () => {
		const sizes = [0, 999, 1000, 1500, 12_345_678, 2_500_000_000_000, null].map((value) =>
			formatBytes(value),
		)

		const rates = [0, 1_500_000, undefined].map((value) => formatRate(value))

		expect(sizes).toEqual(['0 B', '999 B', '1.0 kB', '1.5 kB', '12 MB', '2.5 TB', '–'])
		expect(rates).toEqual(['0 B/s', '1.5 MB/s', '–'])
		expect([formatLimit(null), formatLimit(0), formatLimit(2000)]).toEqual([
			'No limit',
			'No limit',
			'2.0 kB/s',
		])
	})

	it('writes the time left in its two largest units', () => {
		const left = [0, 59, 61, 3600 + 300 + 4, 2 * 86_400 + 3 * 3600, null].map((value) =>
			formatEta(value),
		)

		expect(left).toEqual(['0 s', '59 s', '1 min 1 s', '1 h 5 min', '2 d 3 h', '–'])
	})

	it('only says 100% of a whole transfer', () => {
		const percents = [0, 0.5, 0.9999, 1, 1.2].map((value) => formatPercent(value))

		expect(percents).toEqual(['0%', '50%', '99.9%', '100%', '100%'])
		expect([formatRatio(1.234), formatRatio(null)]).toEqual(['1.23', '–'])
	})

	it('keeps only the list’s own query in its links', () => {
		const query = listQuery(new URL('http://x/downloads?state=seeding&q=%20a%20&other=1&page='))

		const href = listHref(query, { page: '2', state: null })

		expect(query.toString()).toBe('state=seeding&q=a')
		expect(href).toBe('/downloads?q=a&page=2')
		expect(listHref(new URLSearchParams())).toBe('/downloads')
		expect(transferHref('my client', 'a/b')).toBe('/downloads/my%20client/a%2Fb')
	})

	it('reads a transfer back out of its address exactly as it went in', () => {
		const ids = ['a/b', 'a#b', '100%', 'a%2Fb', '%E0%A4%A', 'é ü?x=1&y']

		for (const id of ids) {
			const url = new URL(transferHref('my client/1', id), 'http://octarr.example')

			expect(transferRoute(url)).toEqual({ client: 'my client/1', id })
		}

		expect(transferRoute(new URL('http://octarr.example/downloads/torrents/abc/'))).toEqual({
			client: 'torrents',
			id: 'abc',
		})
		expect(transferRoute(new URL('http://octarr.example/downloads/torrents'))).toBeNull()
		expect(transferRoute(new URL('http://octarr.example/downloads/torrents/%E0%A4'))).toBeNull()
	})

	it("names a transfer's topic as the engine does", () => {
		// The same pairs the engine's own test hashes
		expect(transferTopic('torrents', '0123456789abcdef0123456789abcdef01234567')).toBe(
			'downloads.transfer.t3e40676ff3c4627e',
		)
		expect(transferTopic('my client', 'a/b#c%d')).toBe('downloads.transfer.tb404b87742983713')
	})

	it('opens the stream as a page that watches the downloads', () => {
		expect(watchStream()).toBe('/api/v1/events?watch=downloads')
		expect(watchStream(['downloads.transfer.t1'])).toBe(
			'/api/v1/events?watch=downloads&watch=downloads.transfer.t1',
		)
	})
})
