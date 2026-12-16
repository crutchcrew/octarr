import { afterEach, describe, expect, it, mock, spyOn } from 'bun:test'

import { toast } from '@ui-sdk/web/toast'

import { fieldsOf, mountAction, settle, unanswered } from './confirm-action.testing'

describe('oc-confirm-action', () => {
	afterEach(() => {
		document.body.replaceChildren()
		mock.restore()
	})

	it('is a whole form before the element does anything: it posts that nobody was asked', () => {
		const { form, button } = mountAction()

		const fields = Object.fromEntries(new FormData(form))

		expect(form.method).toBe('post')
		expect(form.action).toBe('http://octarr.test/downloads/remove')
		expect(fields).toEqual({ confirmed: 'false', download: 'dune' })
		expect(button.type).toBe('submit')
	})

	it('opens the dialog instead of posting, and posts nothing while it is open', () => {
		const request = spyOn(globalThis, 'fetch')
		const { button, dialog } = mountAction()
		const prevented: boolean[] = []

		dialog.api.open.mockReturnValue(unanswered())
		document.addEventListener(
			'submit',
			(event) => {
				prevented.push(event.defaultPrevented)
			},
			{ once: true },
		)
		button.click()

		expect(dialog.api.open).toHaveBeenCalledTimes(1)
		expect(prevented).toEqual([true])
		expect(request).not.toHaveBeenCalled()
	})

	it('opens the dialog once, however often the button is pressed', () => {
		const { button, dialog } = mountAction()

		dialog.api.open.mockReturnValue(unanswered())
		button.click()
		button.click()

		expect(dialog.api.open).toHaveBeenCalledTimes(1)
	})

	it.each([
		['cancelled', { returnValue: 'cancel' }],
		['closed with Escape', {}],
		['closed by an answer it does not know', { returnValue: 'Confirm' }],
	])(
		'posts nothing when the dialog is %s, and gives the focus back to the button',
		async (_how, answer) => {
			const request = spyOn(globalThis, 'fetch')
			const { host, button, dialog } = mountAction()

			dialog.api.open.mockResolvedValue(answer)
			button.click()
			await settle()

			expect(request).not.toHaveBeenCalled()
			expect(document.activeElement).toBe(button)
			expect(host.dataset.pending).toBeUndefined()
		},
	)

	it('posts the form once when the reader confirms', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { button, dialog } = mountAction()

		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		button.click()
		await settle()

		expect(request).toHaveBeenCalledTimes(1)
		expect(request.mock.calls[0]?.[1]?.method).toBe('POST')
		expect(fieldsOf(request.mock.calls[0]?.[1])).toEqual({ confirmed: 'true', download: 'dune' })
	})

	it('shows progress on the button while the server works, and sends nothing twice', async () => {
		const answer = Promise.withResolvers<Response>()
		const request = spyOn(globalThis, 'fetch').mockReturnValue(answer.promise)
		const { host, button, dialog } = mountAction()

		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		button.click()
		await settle()
		button.click()
		button.click()
		await settle()

		const during = [
			host.dataset.pending,
			button.getAttribute('aria-busy'),
			button.getAttribute('aria-disabled'),
			button.disabled,
		]

		answer.resolve(Response.json({}))
		await settle()

		expect(during).toEqual(['', 'true', 'true', false])
		expect(request).toHaveBeenCalledTimes(1)
		expect(dialog.api.open).toHaveBeenCalledTimes(1)
		expect(host.dataset.pending).toBeUndefined()
		expect(button.hasAttribute('aria-busy')).toBe(false)
		expect(button.hasAttribute('aria-disabled')).toBe(false)
	})

	it('ends a success with a toast and tells the page it is done', async () => {
		const success = spyOn(toast, 'success')
		const { host, button, dialog } = mountAction()
		const done = mock<(event: Event) => void>()

		spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({ message: 'Dune removed' }))
		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		document.addEventListener('oc-confirm-action:done', done, { once: true })
		button.click()
		await settle()

		expect(success.mock.calls).toEqual([['Dune removed']])
		expect(done).toHaveBeenCalledTimes(1)
		expect(done.mock.calls[0]?.[0]).toMatchObject({
			target: host,
			detail: { message: 'Dune removed' },
		})
	})

	it('says what its attribute says when the server sends no message', async () => {
		const success = spyOn(toast, 'success')
		const { button, dialog } = mountAction()

		spyOn(globalThis, 'fetch').mockResolvedValue(new Response(null, { status: 204 }))
		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		button.click()
		await settle()

		expect(success.mock.calls).toEqual([['Removed']])
	})

	it('goes where the server sends it, and stays busy on the way', async () => {
		const navigate = spyOn(location, 'assign').mockImplementation(() => {
			// The spec's page goes nowhere
		})

		const { host, form, button, dialog } = mountAction()
		const done = mock<(event: Event) => void>()

		// An operation that sends the browser elsewhere stays taken, so this one is no other spec's
		form.setAttribute('action', '/downloads/remove-and-leave')
		spyOn(toast, 'success')
		spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({ redirect: '/downloads' }))
		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		host.addEventListener('oc-confirm-action:done', done)
		button.click()
		await settle()
		button.click()

		expect(navigate.mock.calls).toEqual([['http://octarr.test/downloads']])
		expect(done).not.toHaveBeenCalled()
		expect(host.dataset.pending).toBe('')
		expect(dialog.api.open).toHaveBeenCalledTimes(1)
	})

	it('can be asked again once the answer only moved to a place on this page', async () => {
		const navigate = spyOn(location, 'assign').mockImplementation(() => {
			// The spec's page goes nowhere
		})

		const { host, form, button, dialog } = mountAction()
		const done = mock<(event: Event) => void>()

		form.setAttribute('action', '/downloads/remove-and-scroll')
		spyOn(toast, 'success')
		spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({ redirect: '#downloads' }))
		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		host.addEventListener('oc-confirm-action:done', done)
		button.click()
		await settle()

		const after = [host.dataset.pending, button.hasAttribute('aria-busy')]

		button.click()
		await settle()

		expect(navigate.mock.calls[0]).toEqual(['http://octarr.test/#downloads'])
		expect(after).toEqual([undefined, false])
		expect(done).toHaveBeenCalledTimes(2)
		expect(dialog.api.open).toHaveBeenCalledTimes(2)
	})

	it('shows the server’s refusal and leaves everything as it was', async () => {
		const failure = spyOn(toast, 'error')
		const success = spyOn(toast, 'success')

		const request = spyOn(globalThis, 'fetch')
			.mockResolvedValueOnce(Response.json({ message: 'Sonarr is importing it.' }, { status: 409 }))
			.mockResolvedValueOnce(Response.json({ message: 'Sonarr is importing it.' }, { status: 409 }))

		const { host, form, button, dialog } = mountAction()
		const done = mock<(event: Event) => void>()

		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		host.addEventListener('oc-confirm-action:done', done)
		button.click()
		await settle()

		const afterFirst = request.mock.calls.length

		button.click()
		await settle()

		expect(failure.mock.calls[0]).toEqual(['Sonarr is importing it.'])
		expect(success).not.toHaveBeenCalled()
		expect(done).not.toHaveBeenCalled()
		expect(host.dataset.pending).toBeUndefined()
		expect(button.hasAttribute('aria-disabled')).toBe(false)
		expect(Object.fromEntries(new FormData(form))).toEqual({ confirmed: 'false', download: 'dune' })
		expect(afterFirst).toBe(1)
		expect(request).toHaveBeenCalledTimes(2)
	})

	it('shows its own words when the server gives none, or was never reached', async () => {
		const failure = spyOn(toast, 'error')
		const { host, button, dialog } = mountAction()

		spyOn(globalThis, 'fetch').mockRejectedValue(new TypeError('Failed to fetch'))
		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		button.click()
		await settle()

		expect(failure.mock.calls).toEqual([['The action failed.']])
		expect(host.dataset.pending).toBeUndefined()
	})

	it.each([
		[
			'posts to another origin',
			(form: HTMLFormElement) => {
				form.setAttribute('action', 'https://elsewhere.test/remove')
			},
		],
		[
			'does not post',
			(form: HTMLFormElement) => {
				form.method = 'get'
			},
		],
		[
			'has no dialog to ask with',
			(form: HTMLFormElement) => {
				form.nextElementSibling?.remove()
			},
		],
	])('leaves a form that %s to the browser', (_what, change) => {
		const request = spyOn(globalThis, 'fetch')
		const { form, button, dialog } = mountAction()
		const prevented: boolean[] = []

		change(form)
		document.addEventListener(
			'submit',
			(event) => {
				prevented.push(event.defaultPrevented)
				// The spec's page goes nowhere
				event.preventDefault()
			},
			{ once: true },
		)
		button.click()

		expect(prevented).toEqual([false])
		expect(dialog.api.open).not.toHaveBeenCalled()
		expect(request).not.toHaveBeenCalled()
	})

	it('is defined once, however often its module is asked for', async () => {
		const defined = customElements.get('oc-confirm-action')

		await import('./confirm-action.element')

		expect(customElements.get('oc-confirm-action')).toBe(defined)
	})
})
