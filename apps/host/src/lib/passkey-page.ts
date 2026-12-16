import * as v from 'valibot'

import { Refused } from './passkey-json'

// For the scripts of the pages that use passkeys. Runs in the browser.

/** What one of the passkey endpoints answered: its body when it went well, its message when not. */
export type Reply<Body> = { ok: true; body: Body } | { ok: false; message: string | null }

/** Posts JSON to one of octarr's own endpoints and parses what it answers. */
export async function postJson<Schema extends v.GenericSchema>(
	path: string,
	answer: Schema,
	body = '{}',
): Promise<Reply<v.InferOutput<Schema>>> {
	try {
		const response = await fetch(path, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body,
		})

		const sent: unknown = await response.json()

		if (response.ok) {
			return { ok: true, body: v.parse(answer, sent) }
		}

		const refused = v.safeParse(Refused, sent)

		return { ok: false, message: refused.success ? refused.output.message : null }
	} catch {
		// Offline, or an answer that isn't what was expected: the caller has its own words for that
		return { ok: false, message: null }
	}
}

/** Shows a message in the alert inside `host`, or hides the alert when there is nothing to say. */
export function showMessage(host: HTMLElement, message: string | null): void {
	const alert = host.querySelector<HTMLElement>('[data-slot="alert"]')
	const text = host.querySelector('[data-message]')

	if (alert && text) {
		text.textContent = message
		alert.hidden = message === null
	}
}

/** True when the browser's passkey prompt was closed or timed out, which is a decision and not a failure. */
export function wasDismissed(error: Error): boolean {
	return error.name === 'NotAllowedError' || error.name === 'AbortError'
}
