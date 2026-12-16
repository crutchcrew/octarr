import { describe, expect, it } from 'bun:test'

import { aliasOf, epoch, mayRestore, standing } from './desired'

function form(fields: Record<string, string>): FormData {
	const data = new FormData()

	for (const [name, value] of Object.entries(fields)) {
		data.set(name, value)
	}

	return data
}

describe('desired-state and alias forms', () => {
	it('reads a valid alias form and refuses missing or out-of-range fields', () => {
		expect(aliasOf(form({ app: 'sonarr', seriesId: '12', title: '  Other Name  ' }))).toEqual({
			ok: true,
			value: { app: 'sonarr', seriesId: 12, title: 'Other Name' },
		})
		expect(aliasOf(form({ app: '', seriesId: '12', title: 'Other' })).ok).toBe(false)
		expect(aliasOf(form({ app: 'sonarr', seriesId: '0', title: 'Other' })).ok).toBe(false)
		expect(aliasOf(form({ app: 'sonarr', seriesId: '1.5', title: 'Other' })).ok).toBe(false)
		expect(aliasOf(form({ app: 'sonarr', seriesId: '12', title: '   ' })).ok).toBe(false)
		const longTitle = 'a'.repeat(201)

		expect(aliasOf(form({ app: 'sonarr', seriesId: '12', title: longTitle })).ok).toBe(false)
	})

	it('names restore standings and allows retries only when nothing was put back', () => {
		expect(standing('waiting_for_owner')).toEqual({
			label: 'Waiting for the owner',
			variant: 'warning',
		})
		expect(standing('something_new')).toEqual({ label: 'Something new', variant: 'neutral' })
		expect(mayRestore(null)).toBe(true)
		expect(mayRestore('failed')).toBe(true)
		expect(mayRestore('observed')).toBe(true)
		expect(mayRestore('waiting_for_owner')).toBe(false)
		expect(mayRestore('restored')).toBe(false)
		expect(epoch(null)).toBeNull()
		expect(epoch(1_700_000_000)).toBe(1_700_000_000_000)
	})
})
