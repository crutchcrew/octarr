import { describe, expect, it } from 'bun:test'

import { aliasOf, controlOf, epoch, mayRestore, standing } from './desired'

/** A submitted form holding `entries`. */
function form(entries: Record<string, string>): FormData {
	const data = new FormData()

	for (const [name, value] of Object.entries(entries)) {
		data.set(name, value)
	}

	return data
}

describe('desired-state forms', () => {
	it('reads an alias and trims its title', () => {
		const asked = aliasOf(form({ app: 'sonarr', seriesId: '12', title: '  Another Title ' }))

		expect(asked).toEqual({
			ok: true,
			value: { app: 'sonarr', seriesId: 12, title: 'Another Title' },
		})
	})

	it('refuses an alias without an app, a valid id or a title', () => {
		expect(aliasOf(form({ seriesId: '1', title: 'x' })).ok).toBe(false)
		expect(aliasOf(form({ app: 'sonarr', seriesId: '0', title: 'x' })).ok).toBe(false)
		expect(aliasOf(form({ app: 'sonarr', seriesId: '1.5', title: 'x' })).ok).toBe(false)
		expect(aliasOf(form({ app: 'sonarr', seriesId: '1', title: '   ' })).ok).toBe(false)
		const long = 'x'.repeat(201)

		expect(aliasOf(form({ app: 'sonarr', seriesId: '1', title: long })).ok).toBe(false)
	})

	it('reads each control, an empty limit as none', () => {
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
	})

	it('refuses a control that asks for nothing a client has', () => {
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

	it('says each standing, and an unknown one as written', () => {
		expect(standing('waiting_for_owner')).toEqual({
			label: 'Waiting for the owner',
			variant: 'warning',
		})
		expect(standing('something_new')).toEqual({ label: 'Something new', variant: 'neutral' })
	})

	it('lets a restore be asked for again only when nothing was put back', () => {
		expect(mayRestore(null)).toBe(true)
		expect(mayRestore('declined')).toBe(true)
		expect(mayRestore('failed')).toBe(true)
		expect(mayRestore('waiting_for_owner')).toBe(false)
		expect(mayRestore('in_progress')).toBe(false)
		expect(mayRestore('restored')).toBe(false)
	})

	it('shows seconds as milliseconds', () => {
		expect(epoch(2)).toBe(2000)
		expect(epoch(null)).toBeNull()
	})
})
