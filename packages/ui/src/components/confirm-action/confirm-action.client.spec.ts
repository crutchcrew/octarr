import { afterEach, describe, expect, it, mock, spyOn } from 'bun:test'

import { actionOf, operationOf, submitConfirmed, type ActionOutcome } from './confirm-action.client'
import { fieldsOf, mountAction } from './confirm-action.testing'

/* Reads the operation off the form and posts it, as the element does once the reader agreed. */
async function send(
	form: HTMLFormElement,
	button: HTMLElement,
): Promise<ActionOutcome | undefined> {
	const operation = operationOf(form, button)

	return operation === undefined ? undefined : submitConfirmed(operation)
}

describe('confirmed action', () => {
	afterEach(() => {
		document.body.replaceChildren()
		mock.restore()
	})

	it('posts the form’s own fields to its own address, with the confirmation set', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button } = mountAction()

		await send(form, button)

		const [url, init] = request.mock.calls[0] ?? []

		expect(url).toEqual(new URL('http://octarr.test/downloads/remove'))
		expect(init?.method).toBe('POST')
		expect(fieldsOf(init)).toEqual({ confirmed: 'true', download: 'dune' })
		expect(new Headers(init?.headers).get('Accept')).toBe('application/json')
		expect(init).toMatchObject({ credentials: 'same-origin', redirect: 'error' })
	})

	it('labels a text/plain form as text/plain, with no charset, as the browser would', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button } = mountAction()

		await send(form, button)
		form.setAttribute('enctype', 'text/plain')
		await send(form, button)

		const [urlencoded, plain] = request.mock.calls.map(([, init]) => new Headers(init?.headers))

		expect(urlencoded.has('Content-Type')).toBe(false)
		expect(plain.get('Content-Type')).toBe('text/plain')
		expect(plain.get('Accept')).toBe('application/json')
	})

	it('sends the pressed button’s own name and value, as the browser would', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button } = mountAction()

		button.name = 'mode'
		button.value = 'with-files'
		await send(form, button)

		expect(fieldsOf(request.mock.calls[0]?.[1])).toMatchObject({ mode: 'with-files' })
	})

	it('posts a multipart form as one', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button } = mountAction()

		form.enctype = 'multipart/form-data'
		await send(form, button)

		const body = request.mock.calls[0]?.[1]?.body

		expect(body).toBeInstanceOf(FormData)
		expect(body instanceof FormData && body.get('confirmed')).toBe('true')
	})

	it('reads the address from the attribute, which a field named action cannot hide', () => {
		const { form } = mountAction()

		form.insertAdjacentHTML('beforeend', '<input name="action" value="elsewhere">')

		expect(actionOf(form)?.href).toBe('http://octarr.test/downloads/remove')
	})

	it('never posts to another origin', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button } = mountAction()

		form.setAttribute('action', 'https://elsewhere.test/remove')

		const outcome = await send(form, button)

		expect(request).not.toHaveBeenCalled()
		expect(outcome).toBeUndefined()
	})

	it('sends what the form said when it was read, whatever it says later', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button } = mountAction()
		const operation = operationOf(form, button)

		form.setAttribute('action', '/downloads/remove-all')
		form.querySelector('[name="download"]')?.setAttribute('value', 'andor')

		const outcome = operation && (await submitConfirmed(operation))
		const [url, init] = request.mock.calls[0] ?? []

		expect(outcome?.ok).toBe(true)
		expect(url).toEqual(new URL('http://octarr.test/downloads/remove'))
		expect(fieldsOf(init)).toEqual({ confirmed: 'true', download: 'dune' })
	})

	it('sends an operation once while it is on its way, whichever form it comes from', async () => {
		const answer = Promise.withResolvers<Response>()
		const request = spyOn(globalThis, 'fetch').mockReturnValueOnce(answer.promise)
		const first = mountAction()
		const copy = mountAction()
		const other = mountAction()

		other.form.querySelector('[name="download"]')?.setAttribute('value', 'andor')
		request.mockResolvedValue(Response.json({}))

		const sent = send(first.form, first.button)
		const again = await send(copy.form, copy.button)
		const another = await send(other.form, other.button)

		answer.resolve(Response.json({}))
		await sent

		const afterwards = await send(copy.form, copy.button)

		expect(again).toBeUndefined()
		expect(another?.ok).toBe(true)
		expect(afterwards?.ok).toBe(true)
		expect(request).toHaveBeenCalledTimes(3)
	})

	it.each([
		['an empty answer', () => new Response(null, { status: 204 }), {}],
		['a message', () => Response.json({ message: ' Dune removed ' }), { message: 'Dune removed' }],
		[
			'a place to go',
			() => Response.json({ redirect: '/downloads' }),
			{ redirect: 'http://octarr.test/downloads' },
		],
		[
			'a place on another origin, which is dropped',
			() => Response.json({ redirect: 'https://elsewhere.test/' }),
			{},
		],
		['JSON of another shape', () => Response.json(['done']), {}],
		[
			'a body that is not the JSON it claims to be',
			() => new Response('{', { headers: { 'Content-Type': 'application/json' } }),
			{},
		],
	])('reads a success with %s', async (what, answer, carried) => {
		const { form, button } = mountAction()

		// An operation that sends the browser elsewhere stays taken, so each case has its own
		form.setAttribute('action', `/downloads/remove?case=${encodeURIComponent(what)}`)
		spyOn(globalThis, 'fetch').mockResolvedValue(answer())

		const outcome = await send(form, button)

		expect(outcome).toEqual({ ok: true, message: undefined, redirect: undefined, ...carried })
	})

	it('goes nowhere the answer does not name, wherever the request ended up', async () => {
		const { form, button } = mountAction()
		const landed = Response.json({})

		Object.defineProperty(landed, 'redirected', { value: true })
		Object.defineProperty(landed, 'url', { value: 'http://octarr.test/downloads?removed=dune' })
		spyOn(globalThis, 'fetch').mockResolvedValue(landed)

		const outcome = await send(form, button)

		expect(outcome).toEqual({ ok: true, message: undefined, redirect: undefined })
	})

	it.each([
		[
			'a JSON message',
			() => Response.json({ message: 'Sonarr is importing this download.' }, { status: 409 }),
			'Sonarr is importing this download.',
		],
		[
			'a JSON error',
			() => Response.json({ error: 'Not yours to remove.' }, { status: 403 }),
			'Not yours to remove.',
		],
		[
			'plain text',
			() =>
				new Response('Try again later.\n', {
					status: 503,
					headers: { 'Content-Type': 'text/plain' },
				}),
			'Try again later.',
		],
		[
			'a page, whose markup is no message',
			() =>
				new Response('<h1>Server error</h1>', {
					status: 500,
					headers: { 'Content-Type': 'text/html' },
				}),
			undefined,
		],
		[
			'a redirect it is told about, which a failure never follows',
			() => Response.json({ redirect: '/downloads' }, { status: 400 }),
			undefined,
		],
	])('reads a failure with %s', async (_what, answer, message) => {
		const { form, button } = mountAction()

		spyOn(globalThis, 'fetch').mockResolvedValue(answer())

		const outcome = await send(form, button)

		expect(outcome).toEqual({ ok: false, message, redirect: undefined })
	})

	it('cuts a message that goes on and on', async () => {
		const { form, button } = mountAction()

		spyOn(globalThis, 'fetch').mockResolvedValue(
			Response.json({ message: 'x'.repeat(5000) }, { status: 500 }),
		)

		const outcome = await send(form, button)

		expect(outcome?.message).toHaveLength(300)
	})

	it('answers a request that never reached the server as a failure, without throwing', async () => {
		const { form, button } = mountAction()

		spyOn(globalThis, 'fetch').mockRejectedValue(new TypeError('Failed to fetch'))

		const outcome = await send(form, button)

		expect(outcome).toEqual({ ok: false, message: undefined, redirect: undefined })
	})
})
