/**
 * How the alias, settings, and changes pages read their forms and say what the engine answered.
 * The engine checks every value again; this only turns a form into the ask it sends.
 */
import { field } from '@octarr/core/lib/form'
import type { Asked } from '@octarr/core/lib/standing'

import type { AliasAsk } from '#/server/api'

export { type Asked, epoch, mayRestore, standing } from '@octarr/core/lib/standing'

function refused<T>(message: string): Asked<T> {
	return { ok: false, message }
}

/** The longest alias the engine keeps. */
const ALIAS_LONGEST = 200

/** The alias an add or remove form names, or why it names none. */
export function aliasOf(form: FormData): Asked<AliasAsk> {
	const app = field(form, 'app')
	const seriesId = Number(field(form, 'seriesId'))
	const title = field(form, 'title').trim()

	if (app === '') {
		return refused('Pick the Sonarr the series is in.')
	}

	if (!Number.isSafeInteger(seriesId) || seriesId <= 0) {
		return refused("Enter the series' id in Sonarr, a whole number above zero.")
	}

	if (title === '' || title.length > ALIAS_LONGEST) {
		return refused(`Enter the other title, at most ${ALIAS_LONGEST} characters.`)
	}

	return { ok: true, value: { app, seriesId, title } }
}
