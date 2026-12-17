import { describe, expect, it } from 'bun:test'

import type { DiscoverAnswer, SaveAnswer, TrialAnswer } from '@octarr/core/api/core-saved-apps'
import type { Answer } from '@octarr/core/server/engine/client'

import { type AppsApi, notice, posted } from './apps-page'

/** A posted form of the Apps page. */
function request(fields: Record<string, string>): Request {
	const form = new FormData()

	for (const [name, value] of Object.entries(fields)) {
		form.set(name, value)
	}

	return new Request('http://octarr.example/apps', { method: 'POST', body: form })
}

const sonarr = {
	intent: 'save',
	kind: 'sonarr',
	name: 'sonarr',
	url: 'http://sonarr.example:8989',
	secret: 'the-key',
}

/** What a test has the engine answer, by the call. */
interface Answers {
	tryApp?: Answer<TrialAnswer>
	saveApp?: Answer<SaveAnswer>
	removeApp?: Answer<SaveAnswer>
	discoverApps?: Answer<DiscoverAnswer>
}

/** An engine that answers as a test says, and what it was asked, in order. */
interface Engine {
	api: AppsApi
	asked: string[]
}

const unasked: Answer<never> = { ok: false, status: 500, message: 'not asked' }

function engine(answers: Answers): Engine {
	const asked: string[] = []

	return {
		asked,
		api: {
			tryApp: async () => {
				asked.push('tryApp')

				return answers.tryApp ?? unasked
			},
			saveApp: async () => {
				asked.push('saveApp')

				return answers.saveApp ?? unasked
			},
			removeApp: async () => {
				asked.push('removeApp')

				return answers.removeApp ?? unasked
			},
			discoverApps: async () => {
				asked.push('discoverApps')

				return answers.discoverApps ?? unasked
			},
		},
	}
}

describe('apps page', () => {
	it('saves an app that answers, and goes on to say so', async () => {
		const { api, asked } = engine({
			tryApp: { ok: true, data: { works: true, error: null, drift: false } },
			saveApp: { ok: true, data: { name: 'sonarr', applied: true, problems: [] } },
		})

		const outcome = await posted(api, request(sonarr))

		expect(outcome).toEqual({ to: '/apps?done=saved&app=sonarr' })
		expect(asked).toEqual(['tryApp', 'saveApp'])
	})

	it('saves nothing when the app turns the key down, and keeps what was typed', async () => {
		const { api, asked } = engine({
			tryApp: { ok: true, data: { works: false, error: 'auth', drift: false } },
		})

		const outcome = await posted(api, request(sonarr))

		expect(asked).toEqual(['tryApp'])
		expect(outcome).toMatchObject({
			status: 422,
			unanswered: true,
			failure: 'It answered, but turned the key or password down. Nothing was saved.',
			typed: { name: 'sonarr', url: 'http://sonarr.example:8989' },
		})
	})

	it('saves an app that does not answer when told to all the same', async () => {
		const { api, asked } = engine({
			saveApp: { ok: true, data: { name: 'sonarr', applied: false, problems: ['a problem'] } },
		})

		const outcome = await posted(api, request({ ...sonarr, anyway: 'yes' }))

		expect(asked).toEqual(['saveApp'])
		expect(outcome).toEqual({ to: '/apps?done=held&app=sonarr' })
	})

	it("says the engine's own words when it refuses a form", async () => {
		const { api } = engine({
			tryApp: { ok: false, status: 400, message: 'Sonarr needs its API key.' },
		})

		const outcome = await posted(api, request({ ...sonarr, secret: '' }))

		expect(outcome).toMatchObject({ status: 400, failure: 'Sonarr needs its API key.' })
	})

	it('removes an app and looks for others', async () => {
		const found: DiscoverAnswer = {
			found: [{ kind: 'radarr', title: 'Radarr', url: 'http://radarr:7878' }],
			hosts: 9,
		}

		const { api, asked } = engine({
			removeApp: { ok: true, data: { name: 'sonarr', applied: true, problems: [] } },
			discoverApps: { ok: true, data: found },
		})

		const removed = await posted(api, request({ intent: 'remove', name: 'sonarr' }))
		const looked = await posted(api, request({ intent: 'discover', host: ' nas.local ' }))

		expect(removed).toEqual({ to: '/apps?done=removed&app=sonarr' })
		expect(looked).toMatchObject({ status: 200, found, host: 'nas.local' })
		expect(asked).toEqual(['removeApp', 'discoverApps'])
	})

	it('refuses a form it does not know, and says what a finished one did', async () => {
		const { api, asked } = engine({})

		const outcome = await posted(api, request({ intent: 'format-the-disk' }))

		expect(outcome).toMatchObject({ status: 400 })
		expect(asked).toEqual([])
		expect(notice('saved', 'sonarr')).toBe('sonarr is saved and in use.')
		expect(notice('removed', null)).toBe('The app was removed.')
		expect(notice('held', 'sonarr')).toContain('could not be applied')
		expect(notice('anything', 'sonarr')).toBeNull()
	})
})
