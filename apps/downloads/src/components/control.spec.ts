import { describe, expect, it } from 'bun:test'

import { controlOf } from './control'

function form(fields: Record<string, string>): FormData {
	const data = new FormData()

	for (const [name, value] of Object.entries(fields)) {
		data.set(name, value)
	}

	return data
}

describe('client panel controls', () => {
	it('reads client speed, alternative-speed and active-download controls, refusing bad values', () => {
		expect(
			controlOf(form({ client: 'torrents', control: 'speedLimits', download: '', upload: '512' })),
		).toEqual({
			ok: true,
			value: {
				client: 'torrents',
				control: { control: 'speedLimits', download: null, upload: 512 },
			},
		})
		expect(controlOf(form({ client: 'torrents', control: 'altSpeeds', on: 'true' }))).toEqual({
			ok: true,
			value: { client: 'torrents', control: { control: 'altSpeeds', on: true } },
		})
		expect(controlOf(form({ client: 'torrents', control: 'activeLimit', max: '4' }))).toEqual({
			ok: true,
			value: { client: 'torrents', control: { control: 'activeLimit', max: 4 } },
		})
		expect(controlOf(form({ control: 'altSpeeds', on: 'true' })).ok).toBe(false)
		expect(controlOf(form({ client: 'torrents', control: 'interface' })).ok).toBe(false)
		expect(controlOf(form({ client: 'torrents', control: 'speedLimits', upload: '-1' })).ok).toBe(
			false,
		)
		expect(controlOf(form({ client: 'torrents', control: 'altSpeeds', on: 'maybe' })).ok).toBe(
			false,
		)
		expect(controlOf(form({ client: 'torrents', control: 'activeLimit', max: 'all' })).ok).toBe(
			false,
		)
	})
})
