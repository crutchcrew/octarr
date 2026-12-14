import { afterEach, describe, expect, it, mock, spyOn } from 'bun:test'

import {
	choose,
	mountAction,
	settle,
	unanswered,
	withFileInput,
	type Answer,
} from './confirm-action.testing'

describe('oc-confirm-action question', () => {
	afterEach(() => {
		document.body.replaceChildren()
		mock.restore()
	})

	it('takes the question back when the form changes under the open dialog', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button, dialog } = mountAction()
		const answer = Promise.withResolvers<Answer>()

		dialog.api.open.mockReturnValueOnce(answer.promise).mockReturnValue(unanswered())
		button.click()
		dialog.open = true
		// A region fetched again writes another record into the form
		form.querySelector('[name="download"]')?.setAttribute('value', 'andor')
		await settle()

		const closed = !dialog.open

		answer.resolve({ returnValue: 'confirm' })
		await settle()
		button.click()

		expect(closed).toBe(true)
		expect(request).not.toHaveBeenCalled()
		expect(dialog.api.open).toHaveBeenCalledTimes(2)
	})

	it('posts nothing when the address changed under the open dialog', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button, dialog } = mountAction()
		const answer = Promise.withResolvers<Answer>()

		dialog.api.open.mockReturnValue(answer.promise)
		button.click()
		form.setAttribute('action', '/downloads/remove-all')
		await settle()
		answer.resolve({ returnValue: 'confirm' })
		await settle()

		expect(dialog.open).toBe(false)
		expect(request).not.toHaveBeenCalled()
	})

	it('posts nothing when a script set a field before the answer, which leaves no trace', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { host, form, button, dialog } = mountAction()
		const answer = Promise.withResolvers<Answer>()

		form.insertAdjacentHTML('afterbegin', '<input type="checkbox" name="files" value="keep">')
		dialog.api.open.mockReturnValue(answer.promise)
		button.click()

		const box = form.querySelector('input')

		if (box) {
			box.checked = true
		}

		answer.resolve({ returnValue: 'confirm' })
		await settle()

		expect(request).not.toHaveBeenCalled()
		expect(host.dataset.pending).toBeUndefined()
	})

	it('takes the question back when it leaves the page', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { host, button, dialog } = mountAction()
		const answer = Promise.withResolvers<Answer>()

		dialog.api.open.mockReturnValue(answer.promise)
		button.click()
		dialog.open = true
		host.remove()

		const closed = !dialog.open

		answer.resolve({ returnValue: 'confirm' })
		await settle()

		expect(closed).toBe(true)
		expect(request).not.toHaveBeenCalled()
	})

	it('sends an operation that is on its way from another form no second time', async () => {
		const answer = Promise.withResolvers<Response>()
		const request = spyOn(globalThis, 'fetch').mockReturnValue(answer.promise)
		const first = mountAction()

		first.dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		first.button.click()
		await settle()

		// A region fetched again brings a new copy of the form while the first one waits
		const copy = mountAction()

		copy.dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		copy.button.click()
		await settle()

		const during = [request.mock.calls.length, copy.host.dataset.pending]

		answer.resolve(Response.json({}))
		await settle()

		expect(during).toEqual([1, undefined])
		expect(request).toHaveBeenCalledTimes(1)
	})

	it('posts nothing when a swap put another form in place of the one it asked about', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { host, form, button, dialog } = mountAction()
		const answer = Promise.withResolvers<Answer>()

		dialog.api.open.mockReturnValue(answer.promise)
		button.click()
		dialog.open = true
		// The same markup again, as a region fetched again brings it: the host and dialog stay
		form.replaceWith(form.cloneNode(true))
		await settle()

		const closed = !dialog.open

		answer.resolve({ returnValue: 'confirm' })
		await settle()

		expect(host.isConnected).toBe(true)
		expect(closed).toBe(true)
		expect(request).not.toHaveBeenCalled()
	})

	it('posts nothing when the form’s encoding changed under the open dialog', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button, dialog } = mountAction()
		const answer = Promise.withResolvers<Answer>()

		dialog.api.open.mockReturnValue(answer.promise)
		button.click()
		dialog.open = true
		form.setAttribute('enctype', 'multipart/form-data')
		await settle()

		const closed = !dialog.open

		answer.resolve({ returnValue: 'confirm' })
		await settle()

		expect(closed).toBe(true)
		expect(request).not.toHaveBeenCalled()
	})

	it('posts nothing when another file of the same name was chosen before the answer', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button, dialog } = mountAction()
		const answer = Promise.withResolvers<Answer>()
		const input = withFileInput(form)

		choose(input, new File(['one'], 'cover.png', { type: 'image/png', lastModified: 1 }))
		dialog.api.open.mockReturnValue(answer.promise)
		button.click()
		choose(input, new File(['one'], 'cover.png', { type: 'image/png', lastModified: 1 }))
		answer.resolve({ returnValue: 'confirm' })
		await settle()

		expect(request).not.toHaveBeenCalled()
	})

	it('posts a form whose optional file input was left empty', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button, dialog } = mountAction()

		form.setAttribute('action', '/downloads/remove?case=no-file')
		withFileInput(form)
		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		button.click()
		await settle()

		expect(request).toHaveBeenCalledTimes(1)
	})

	it('posts nothing when the button’s own encoding changed under the open dialog', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { button, dialog } = mountAction()
		const answer = Promise.withResolvers<Answer>()

		dialog.api.open.mockReturnValue(answer.promise)
		button.click()
		dialog.open = true
		button.setAttribute('formenctype', 'multipart/form-data')
		await settle()

		const closed = !dialog.open

		answer.resolve({ returnValue: 'confirm' })
		await settle()

		expect(closed).toBe(true)
		expect(request).not.toHaveBeenCalled()
	})

	it('posts a file that was read again unchanged', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button, dialog } = mountAction()

		form.setAttribute('action', '/downloads/remove?case=unchanged-file')
		choose(withFileInput(form), new File(['one'], 'cover.png', { type: 'image/png' }))
		dialog.api.open.mockResolvedValue({ returnValue: 'confirm' })
		button.click()
		await settle()

		expect(request).toHaveBeenCalledTimes(1)
	})
})
