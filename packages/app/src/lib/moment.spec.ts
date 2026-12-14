import { describe, expect, it } from 'bun:test'

import { machineMoment, moment } from './moment'

describe('moment', () => {
	it('writes a moment in UTC and says so', () => {
		const written = moment(Date.UTC(2026, 11, 14, 9, 5))

		expect(written).toBe('14 Dec 2026, 09:05 UTC')
	})

	it('gives the machine the same moment', () => {
		const written = machineMoment(Date.UTC(2026, 11, 14, 9, 5))

		expect(written).toBe('2026-12-14T09:05:00.000Z')
	})
})
