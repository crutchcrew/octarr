import type { DiscoverAnswer } from '@octarr/core/api/core-saved-apps'
import { field } from '@octarr/core/lib/form'
import type { EngineApi, SavedAppForm } from '@octarr/core/server/engine/client'

import { appOf, trialProblem } from './apps-form'

/** The part of the engine's API the page's forms write through. */
export type AppsApi = Pick<EngineApi, 'tryApp' | 'saveApp' | 'removeApp' | 'discoverApps'>

/** What the Apps page shows after a form it could not follow with a redirect. */
export interface Shown {
	to?: undefined
	/** The status the page answers with. */
	status: number
	/** What went wrong, in words. */
	failure: string | null
	/** The app the form held, to show again without its credential. */
	typed: SavedAppForm | null
	/** The app did not answer: the form offers to save it all the same. */
	unanswered: boolean
	/** What a look found. */
	found: DiscoverAnswer | null
	/** The host a look was asked to try besides the usual ones. */
	host: string
}

/** What a posted form of the Apps page comes to: a page to go to, or the page again. */
export type Posted = { to: string } | Shown

const nothing: Shown = {
	status: 200,
	failure: null,
	typed: null,
	unanswered: false,
	found: null,
	host: '',
}

function done(what: string, app: string): Posted {
	return { to: `/apps?${new URLSearchParams({ done: what, app })}` }
}

/**
 * Saves the app a form holds, once it answered: a wrong key is found now, not in a minute on a
 * red badge. `anyway` saves one that is switched off for the moment.
 */
async function save(api: AppsApi, request: Request, form: FormData): Promise<Posted> {
	const typed = appOf(form)
	const refused = { ...nothing, typed }

	if (field(form, 'anyway') !== 'yes') {
		const trial = await api.tryApp(request, typed)

		if (!trial.ok) {
			return { ...refused, status: trial.status, failure: trial.message }
		}

		const problem = trialProblem(trial.data)

		if (problem !== null) {
			return {
				...refused,
				status: 422,
				failure: `${problem} Nothing was saved.`,
				unanswered: true,
			}
		}
	}

	const saved = await api.saveApp(request, typed)

	if (!saved.ok) {
		return { ...refused, status: saved.status, failure: saved.message }
	}

	return done(saved.data.applied ? 'saved' : 'held', saved.data.name)
}

async function remove(api: AppsApi, request: Request, form: FormData): Promise<Posted> {
	const removed = await api.removeApp(request, field(form, 'name'))

	return removed.ok
		? done('removed', removed.data.name)
		: { ...nothing, status: removed.status, failure: removed.message }
}

async function look(api: AppsApi, request: Request, form: FormData): Promise<Posted> {
	const host = field(form, 'host').trim()
	const found = await api.discoverApps(request, host === '' ? null : host)

	return found.ok
		? { ...nothing, found: found.data, host }
		: { ...nothing, status: found.status, failure: found.message, host }
}

/** Does what a posted form of the Apps page asks. */
export async function posted(api: AppsApi, request: Request): Promise<Posted> {
	const form = await request.formData()

	switch (field(form, 'intent')) {
		case 'save': {
			return save(api, request, form)
		}

		case 'remove': {
			return remove(api, request, form)
		}

		case 'discover': {
			return look(api, request, form)
		}

		default: {
			return { ...nothing, status: 400, failure: 'That form is not one this page knows.' }
		}
	}
}

/** What the page says after each form it followed with a redirect, about the app named. */
const notices = new Map<string, (name: string) => string>([
	['saved', (name) => `${name} is saved and in use.`],
	['held', (name) => `${name} is saved, but it could not be applied. See why below.`],
	['removed', (name) => `${name} was removed.`],
])

/** What the page says after a form it followed with a redirect. */
export function notice(what: string | null, app: string | null): string | null {
	const say = what === null ? undefined : notices.get(what)

	return say === undefined ? null : say(app ?? 'The app')
}
