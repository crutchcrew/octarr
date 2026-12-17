import type { AsksView, KindView, SavedView, TrialAnswer } from '@octarr/core/api/core-saved-apps'
import { field } from '@octarr/core/lib/form'
import type { SavedAppForm } from '@octarr/core/server/engine/client'

/** What the form of a kind asks for besides the address. */
export interface Asked {
	/** A user name beside the secret. */
	username: boolean
	/** What the secret is called, or null when the kind takes none. */
	secret: string | null
	/** Whether the app cannot be saved without the secret. */
	required: boolean
	/** What to say under the fields. */
	hint: string
}

const asked: Record<AsksView, Asked> = {
	nothing: { username: false, secret: null, required: false, hint: 'It needs no key.' },
	key: {
		username: false,
		secret: 'API key',
		required: true,
		hint: 'In the app: Settings, then General, then API Key.',
	},
	optional_key: {
		username: false,
		secret: 'API key',
		required: false,
		hint: 'Leave it empty if the app asks for none.',
	},
	optional_login: {
		username: true,
		secret: 'Password',
		required: false,
		hint: 'Leave both empty if the app asks for no sign-in.',
	},
	key_or_login: {
		username: true,
		secret: 'Token or password',
		required: false,
		hint: 'A token alone, a user name with its password, or neither.',
	},
}

/** What the form of an app that signs in with `asks` shows. */
export function fieldsOf(asks: AsksView): Asked {
	return asked[asks]
}

/** The address a kind usually has, to start from: its name as a host and its usual port. */
export function usualAddress(kind: KindView): string {
	return `http://${kind.kind}:${kind.port}`
}

/** A name for a new app of `kind` that no app in `taken` has: `sonarr`, then `sonarr-2`. */
export function freeName(kind: string, taken: readonly string[]): string {
	if (!taken.includes(kind)) {
		return kind
	}

	let number = 2

	while (taken.includes(`${kind}-${number}`)) {
		number += 1
	}

	return `${kind}-${number}`
}

/** The app a posted form describes. Only the address is trimmed: a password may end in a space. */
export function appOf(form: FormData): SavedAppForm {
	return {
		kind: field(form, 'kind'),
		name: field(form, 'name').trim(),
		url: field(form, 'url').trim(),
		username: field(form, 'username'),
		secret: field(form, 'secret'),
		keep: field(form, 'keep') === 'yes',
		replace: field(form, 'replace') === 'yes',
	}
}

/** What the form starts from when it changes a saved app: all but its credential. */
export function formOf(saved: SavedView): SavedAppForm {
	return {
		kind: saved.kind,
		name: saved.name,
		url: saved.url,
		username: '',
		secret: '',
		keep: true,
		replace: true,
	}
}

const failures = new Map<string, string>([
	['auth', 'It answered, but turned the key or password down.'],
	['connect', 'Nothing answers at that address. Check the host and the port.'],
	['timeout', 'It did not answer in time. Check the address, and that the app is running.'],
	['reset', 'The connection was cut before it answered.'],
	[
		'status',
		'Something answers there, but not as this kind of app. Check the address and its path.',
	],
	['decode', 'Something answers there, but not as this kind of app. Check the kind.'],
	['unsupported', 'This version of the app is one octarr cannot work with.'],
])

/** Why a try of an app failed, in words, or null when it worked. */
export function trialProblem(trial: TrialAnswer): string | null {
	if (trial.works) {
		return null
	}

	return (
		(trial.error === null ? undefined : failures.get(trial.error)) ??
		'It did not answer as expected.'
	)
}
