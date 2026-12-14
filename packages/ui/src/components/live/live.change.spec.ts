import { describe, expect, it } from 'bun:test'

import { parseChange, topicMatches } from './live.change'

describe('live change', () => {
	it.each([
		['downloads', 'downloads', true],
		['healer', 'healer.incidents', true],
		['healer', 'healer.incidents.open', true],
		['healer.incidents', 'healer.incidents', true],
		['heal', 'healer.incidents', false],
		['healer.incidents', 'healer', false],
		['downloads', 'healer', false],
	])('a region listening to "%s" hears "%s": %p', (listened, changed, heard) => {
		const matches = topicMatches(listened, changed)

		expect(matches).toBe(heard)
	})

	it('reads the data of a change event', () => {
		const change = parseChange('{"topics": ["downloads", "healer.incidents"], "version": 123}')

		expect(change).toEqual({ topics: ['downloads', 'healer.incidents'], version: 123 })
	})

	it.each([
		['is not JSON', 'downloads'],
		['has no topics', '{"version": 1}'],
		['names a topic that is no string', '{"topics": [1]}'],
		['is not an object', '"downloads"'],
	])('reads nothing from data that %s', (_what, data) => {
		const change = parseChange(data)

		expect(change).toBeUndefined()
	})
})
