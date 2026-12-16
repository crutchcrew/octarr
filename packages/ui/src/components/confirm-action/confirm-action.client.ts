import * as v from 'valibot'

import { sameOrigin } from '../../lib/same-origin'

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
 *   message to show, and where to send the browser, on this origin. Both are optional.
 * - failure with any other status. The message is `message` (or `error`) of a JSON body, or the
 *   text of a `text/plain` one.
 * - never with a redirect. The browser would follow it before a script could look, to another
 *   origin too, and a 307 or 308 would send the confirmed fields there again. A redirect fails
 *   the request, and the reader is told the action failed, whatever the server did before it.
 */
export interface ActionOutcome {
	ok: boolean
	message: string | undefined
	/* Where the server sends the browser, on this origin. */
	redirect: string | undefined
}

const LONGEST_MESSAGE = 300

const FAILED: ActionOutcome = { ok: false, message: undefined, redirect: undefined }

/**
 * What the reader is asked to agree to, taken from the form at that moment: where it posts and
 * every field, with the confirmation set. It is what gets sent, whatever the form says later.
 */
export interface Operation {
	url: URL
	/* The fields, encoded the way the form or the pressed button says. */
	body: FormData | URLSearchParams | string
	/* That encoding, once its spelling is settled. */
	enctype: string
	/*
	 * The same for the same address, encoding and fields, whichever form they came from. A file
	 * is known by the very `File` it is and what it says of itself: the same file read again
	 * matches, another one of the same name does not.
	 */
	key: string
}

/* The operations on their way to the server, from anywhere on the page. */
const pending = new Set<string>()

/* A number for every file a form was read with, so two files of one name stay two. */
const files = new WeakMap<File, number>()

let filesSeen = 0

function fileToken(file: File): string {
	// A file input nobody chose a file in gives a new empty file on every read: it is no file
	if (file.name === '' && file.size === 0) {
		return 'none'
	}

	let id = files.get(file)

	if (id === undefined) {
		filesSeen += 1
		id = filesSeen
		files.set(file, id)
	}

	return JSON.stringify([id, file.name, file.size, file.type, file.lastModified])
}

/* How the form encodes its fields. One the browser does not know is the one it uses instead. */
const ENCODINGS = new Set([
	'application/x-www-form-urlencoded',
	'multipart/form-data',
	'text/plain',
])

/*
 * How the fields are encoded: as the pressed button says, or else the form. The attributes, as
 * the browser reads them: the form's property hides behind a control named `enctype`, and knows
 * nothing of the button. A value the browser does not know is the one it uses instead.
 */
function encodingOf(form: HTMLFormElement, submitter: HTMLElement | null): string {
	const named = submitter?.getAttribute('formenctype') ?? form.getAttribute('enctype') ?? ''
	const type = named.toLowerCase()

	return ENCODINGS.has(type) ? type : 'application/x-www-form-urlencoded'
}

/* Every line break as CR LF, which is how the browser's `text/plain` encoding writes them. */
function crlf(text: string): string {
	return text.replaceAll(/\r\n|\r|\n/gu, '\r\n')
}

/* The browser's `text/plain` encoding: a `name=value` line for every field, a file by its name. */
function plainText(data: FormData): string {
	return Array.from(data, ([name, value]) => {
		const text = value instanceof File ? value.name : value

		return `${crlf(name)}=${crlf(text)}\r\n`
	}).join('')
}

/* An address up to its `#`, which is where the document it names ends. */
function withoutFragment(href: string): string {
	const hash = href.indexOf('#')

	return hash === -1 ? href : href.slice(0, hash)
}

/**
 * Whether going to an address stays in this document: it has a `#`, and only what comes after it
 * differs from where the page is, so the page stays as it is and scrolls.
 */
export function isSameDocument(address: string): boolean {
	const url = sameOrigin(address)

	// Without a `#` the browser loads the address, even this page's own. A `?` with nothing after
	// it is another address than none
	return (
		address.includes('#') &&
		url !== undefined &&
		withoutFragment(url.href) === withoutFragment(location.href)
	)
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

	return {
		ok: true,
		message: clip(answer.message),
		// The browser is sent nowhere but this origin, whatever the answer says
		redirect: answer.redirect === undefined ? undefined : sameOrigin(answer.redirect)?.href,
	}
}

/* The body the browser would send in the encoding given, which fetch then labels to match. */
function bodyOf(
	enctype: string,
	data: FormData,
	fields: URLSearchParams,
): FormData | URLSearchParams | string {
	if (enctype === 'multipart/form-data') {
		return data
	}

	return enctype === 'text/plain' ? plainText(data) : fields
}

/**
 * Reads the operation off the form: its fields the way the browser would post them, with the
 * confirmation set. Undefined for a form that posts to another origin, which is never fetched,
 * and for a button that is no longer the form's.
 */
export function operationOf(
	form: HTMLFormElement,
	submitter: HTMLElement | null,
): Operation | undefined {
	const url = actionOf(form)

	if (url === undefined) {
		return undefined
	}

	try {
		const data = new FormData(form, submitter)
		const fields = new URLSearchParams()
		const entries: string[][] = []

		data.set(CONFIRMED_FIELD, 'true')

		for (const [name, value] of data) {
			// A file has no place in a form that is not multipart: the browser would send its name
			fields.append(name, value instanceof File ? value.name : value)
			entries.push(value instanceof File ? [name, 'file', fileToken(value)] : [name, value])
		}

		const enctype = encodingOf(form, submitter)

		return {
			url,
			body: bodyOf(enctype, data, fields),
			enctype,
			key: JSON.stringify([url.href, enctype, entries]),
		}
	} catch {
		return undefined
	}
}

async function send(operation: Operation): Promise<ActionOutcome> {
	try {
		const response = await fetch(operation.url, {
			method: 'POST',
			body: operation.body,
			// The browser labels a text/plain form without a charset; fetch would add one
			headers:
				operation.enctype === 'text/plain'
					? { Accept: 'application/json', 'Content-Type': 'text/plain' }
					: { Accept: 'application/json' },
			credentials: 'same-origin',
			redirect: 'error',
		})

		return await readOutcome(response)
	} catch {
		return FAILED
	}
}

/**
 * Posts an operation the reader agreed to. It never throws: a request that fails is an outcome
 * that is not ok. Undefined says nothing was sent, because the same operation is on its way
 * already, from this form or from another like it: a region that was fetched again while the
 * first waited may hold a new copy of the form.
 */
export async function submitConfirmed(operation: Operation): Promise<ActionOutcome | undefined> {
	if (pending.has(operation.key)) {
		return undefined
	}

	pending.add(operation.key)

	const outcome = await send(operation)

	// On the way to another page it stays taken: nothing here is sent again. A redirect within
	// this document leaves the page where it is, and the operation free
	if (outcome.redirect === undefined || isSameDocument(outcome.redirect)) {
		pending.delete(operation.key)
	}

	return outcome
}
