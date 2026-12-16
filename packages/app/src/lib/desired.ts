/**
 * How the alias, settings, changes and client pages read their forms and say what the engine
 * answered. The engine checks every value again; this only turns a form into the ask it sends.
 */
import type { BadgeVariant } from '@octarr/ui/badge'

import { field } from '#/lib/form'
import { spoken } from '#/lib/healer'
import type { AliasAsk, ClientControl } from '#/server/engine/client'

/** A form read into what it asks, or the words for one that asks for nothing. */
export type Asked<T> = { ok: true; value: T } | { ok: false; message: string }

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

/** A limit field: empty is no limit, anything else a whole number of KiB/s from zero up. */
function limit(form: FormData, name: string): number | null | undefined {
	const raw = field(form, name).trim()

	if (raw === '') {
		return null
	}

	const value = Number(raw)

	return Number.isSafeInteger(value) && value >= 0 ? value : undefined
}

/** The client a control form is for and what it asks of it, or why it asks nothing. */
export function controlOf(form: FormData): Asked<{ client: string; control: ClientControl }> {
	const client = field(form, 'client')

	if (client === '') {
		return refused('Pick a download client.')
	}

	switch (field(form, 'control')) {
		case 'speedLimits': {
			const download = limit(form, 'download')
			const upload = limit(form, 'upload')

			if (download === undefined || upload === undefined) {
				return refused('Enter each limit in KiB/s as a whole number, or leave it empty.')
			}

			return { ok: true, value: { client, control: { control: 'speedLimits', download, upload } } }
		}

		case 'altSpeeds': {
			const on = field(form, 'on')

			if (on !== 'true' && on !== 'false') {
				return refused('Say whether the alternative speeds go on or off.')
			}

			return { ok: true, value: { client, control: { control: 'altSpeeds', on: on === 'true' } } }
		}

		case 'activeLimit': {
			const max = Number(field(form, 'max'))

			if (!Number.isSafeInteger(max) || max < 0) {
				return refused('Enter how many transfers may run at once, a whole number.')
			}

			return { ok: true, value: { client, control: { control: 'activeLimit', max } } }
		}

		default: {
			return refused('That form asks nothing of the client.')
		}
	}
}

/** How a restore or a control stands, and the badge it gets. */
const standings = new Map<string, { label: string; variant: BadgeVariant }>([
	['observed', { label: 'Observed only', variant: 'neutral' }],
	['waiting_for_owner', { label: 'Waiting for the owner', variant: 'warning' }],
	['restored', { label: 'Put back', variant: 'success' }],
	['already_done', { label: 'Already as it was', variant: 'success' }],
	['blocked', { label: 'Blocked', variant: 'warning' }],
	['refused', { label: 'Refused', variant: 'destructive' }],
	['failed', { label: 'Failed', variant: 'destructive' }],
	['unverified', { label: 'Not confirmed yet', variant: 'warning' }],
	['escalated', { label: 'Handed to the owner', variant: 'warning' }],
	['declined', { label: 'Turned down', variant: 'neutral' }],
	['in_progress', { label: 'On its way', variant: 'info' }],
	['undone', { label: 'Undone', variant: 'neutral' }],
])

/** The standings after which a restore may be asked for again: nothing was put back. */
const RETRYABLE = new Set(['failed', 'refused', 'blocked', 'observed', 'declined', 'undone'])

/** Whether a restore that came to `status`, or was never asked for, may be asked for now. */
export function mayRestore(status: string | null): boolean {
	return status === null || RETRYABLE.has(status)
}

/** A restore's standing as the page says it. */
export function standing(status: string): { label: string; variant: BadgeVariant } {
	return standings.get(status) ?? { label: spoken(status), variant: 'neutral' }
}

/** Unix seconds as the epoch milliseconds the time element reads. */
export function epoch(seconds: number | null): number | null {
	return seconds === null ? null : seconds * 1000
}
