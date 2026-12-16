import { field } from '@octarr/core/lib/form'
import type { Asked } from '@octarr/core/lib/standing'

/** One control of a download client's panel, proposed to the kernel. */
export type ClientControl =
	| { control: 'speedLimits'; download: number | null; upload: number | null }
	| { control: 'altSpeeds'; on: boolean }
	| { control: 'activeLimit'; max: number }

function refused<T>(message: string): Asked<T> {
	return { ok: false, message }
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
