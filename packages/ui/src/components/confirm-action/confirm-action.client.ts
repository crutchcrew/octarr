import * as v from 'valibot'

/**
 * The field that tells the server whether the browser already asked. The form carries it as
 * `false`, so a plain post (scripts off, or the element not upgraded yet) is answered with a page
 * that asks for confirmation. A post the element sends after the reader agreed carries `true`.
 */
export const CONFIRMED_FIELD = 'confirmed'

/**
 * What the server made of a confirmed action.
 *
 * The request is the form's own post, with `Accept: application/json`. The server answers:
 *
 * - success with any 2xx. A JSON body may carry `{"message": "…", "redirect": "/path"}`: the
 *   message to show, and where to send the browser. Both are optional. A redirect answer (303)
 *   works too, but its target is fetched once here and once more by the browser, so a message kept
 *   for the next page view would be spent on the first.
 * - failure with any other status. The message is `message` (or `error`) of a JSON body, or the
 *   text of a `text/plain` one.
 */
export interface ActionOutcome {
	ok: boolean
	message: string | undefined
	/* Where the server sends the browser, on this origin. */
	redirect: string | undefined
}

const LONGEST_MESSAGE = 300

const FAILED: ActionOutcome = { ok: false, message: undefined, redirect: undefined }

function sameOrigin(address: string): URL | undefined {
	try {
		const url = new URL(address, document.baseURI)

		return url.origin === location.origin ? url : undefined
	} catch {
		return undefined
	}
}

/** Where the form posts, or undefined when that is another origin, which is never fetched. */
export function actionOf(form: HTMLFormElement): URL | undefined {
	// The attribute, because a field named `action` hides the property
	return sameOrigin(form.getAttribute('action') ?? '')
}

/* What a JSON answer may carry. Anything else in it is not ours to read. */
const Answer = v.object({
	message: v.optional(v.string()),
	error: v.optional(v.string()),
	redirect: v.optional(v.string()),
})

function clip(message: string | undefined): string | undefined {
	const words = message?.trim() ?? ''

	return words === '' ? undefined : words.slice(0, LONGEST_MESSAGE)
}

async function readAnswer(response: Response): Promise<v.InferOutput<typeof Answer>> {
	const type = response.headers.get('Content-Type') ?? ''

	try {
		if (type.includes('text/plain')) {
			return { message: await response.text() }
		}

		if (type.includes('json')) {
			const answer = v.safeParse(Answer, await response.json())

			return answer.success ? answer.output : {}
		}
	} catch {
		// A body that does not parse says nothing: the status alone decides
	}

	return {}
}

async function readOutcome(response: Response): Promise<ActionOutcome> {
	const answer = await readAnswer(response)

	if (!response.ok) {
		return { ok: false, message: clip(answer.message ?? answer.error), redirect: undefined }
	}

	const target = answer.redirect ?? (response.redirected ? response.url : undefined)

	return {
		ok: true,
		message: clip(answer.message),
		// The browser is sent nowhere but this origin, whatever the answer says
		redirect: target === undefined ? undefined : sameOrigin(target)?.href,
	}
}

/* The form's fields the way the browser would post them, with the confirmation set. */
function bodyOf(form: HTMLFormElement, submitter: HTMLElement | null): FormData | URLSearchParams {
	const data = new FormData(form, submitter)

	data.set(CONFIRMED_FIELD, 'true')

	if (form.enctype === 'multipart/form-data') {
		return data
	}

	const fields = new URLSearchParams()

	for (const [name, value] of data) {
		// A file has no place in a form that is not multipart: the browser would send its name
		fields.append(name, value instanceof File ? value.name : value)
	}

	return fields
}

/**
 * Posts the form after the reader agreed: its own fields, with the confirmation field set to
 * `true`. It never throws: a request that fails is an outcome that is not ok.
 */
export async function submitConfirmed(
	form: HTMLFormElement,
	submitter: HTMLElement | null,
): Promise<ActionOutcome> {
	const url = actionOf(form)

	if (url === undefined) {
		return FAILED
	}

	try {
		const response = await fetch(url, {
			method: 'POST',
			body: bodyOf(form, submitter),
			headers: { Accept: 'application/json' },
			credentials: 'same-origin',
		})

		return await readOutcome(response)
	} catch {
		return FAILED
	}
}
