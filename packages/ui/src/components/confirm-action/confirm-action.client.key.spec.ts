import { afterEach, describe, expect, it, mock, spyOn } from 'bun:test'

import { isSameDocument, operationOf, submitConfirmed } from './confirm-action.client'
import { choose, mountAction, withFileInput } from './confirm-action.testing'

describe('confirmed action key', () => {
	afterEach(() => {
		document.body.replaceChildren()
		mock.restore()
	})

	it('keys an operation by how its form encodes the fields, read as the browser reads it', () => {
		const { form, button } = mountAction()
		const plain = operationOf(form, button)?.key

		form.setAttribute('enctype', 'Multipart/Form-Data')

		const multipart = operationOf(form, button)?.key

		form.setAttribute('enctype', 'nothing it knows')

		const unknown = operationOf(form, button)?.key

		expect(multipart).not.toBe(plain)
		expect(unknown).toBe(plain)
	})

	it('knows a file read again for the same, and another file of the same name for another', () => {
		const { form, button } = mountAction()
		const input = withFileInput(form)

		choose(input, new File(['dune'], 'cover.png', { type: 'image/png', lastModified: 1 }))

		const first = operationOf(form, button)?.key
		const again = operationOf(form, button)?.key

		choose(input, new File(['dune'], 'cover.png', { type: 'image/png', lastModified: 1 }))

		expect(again).toBe(first)
		expect(operationOf(form, button)?.key).not.toBe(first)
	})

	it('keys a file input nobody chose a file in the same on every read', () => {
		const { form, button } = mountAction()

		withFileInput(form)

		const first = operationOf(form, button)?.key
		const again = operationOf(form, button)?.key

		expect(first).toBeDefined()
		expect(again).toBe(first)
	})

	it('encodes the fields as the pressed button says, over the form', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(Response.json({}))
		const { form, button } = mountAction()
		const plain = operationOf(form, button)?.key

		button.setAttribute('formenctype', 'multipart/form-data')

		const operation = operationOf(form, button)
		const outcome = operation && (await submitConfirmed(operation))

		expect(operation?.key).not.toBe(plain)
		expect(outcome?.ok).toBe(true)
		expect(request.mock.calls[0]?.[1]?.body).toBeInstanceOf(FormData)
	})

	it('reads the form’s own encoding, which a control named enctype cannot hide', () => {
		const { form, button } = mountAction()

		form.setAttribute('enctype', 'multipart/form-data')
		form.insertAdjacentHTML('beforeend', '<input name="enctype" value="text/plain">')
		// What the browser's form does with a control of that name: the property is the control
		Object.defineProperty(form, 'enctype', { value: form.querySelector('[name="enctype"]') })

		const operation = operationOf(form, button)

		expect(operation?.body).toBeInstanceOf(FormData)
	})

	it('sends a text/plain form as lines of text, as the browser would', () => {
		const { form, button } = mountAction()

		form.setAttribute('enctype', 'TEXT/PLAIN')

		const operation = operationOf(form, button)

		expect(operation?.body).toBe('confirmed=true\r\ndownload=dune\r\n')
	})

	it('writes every line break in a text/plain field as CR LF, as the browser would', () => {
		const { form, button } = mountAction()
		const note = document.createElement('textarea')

		form.setAttribute('enctype', 'text/plain')
		note.name = 'note\rto self'
		note.value = 'one\ntwo\rthree\r\nfour'
		form.prepend(note)

		const operation = operationOf(form, button)

		expect(operation?.body).toBe(
			'note\r\nto self=one\r\ntwo\r\nthree\r\nfour\r\nconfirmed=true\r\ndownload=dune\r\n',
		)
	})

	it('sends two files of one name side by side, and the same file once', async () => {
		const answer = Promise.withResolvers<Response>()
		const request = spyOn(globalThis, 'fetch').mockReturnValueOnce(answer.promise)
		const first = mountAction()
		const second = mountAction()
		const cover = new File(['one'], 'cover.png', { type: 'image/png' })

		choose(withFileInput(first.form), cover)
		choose(withFileInput(second.form), new File(['two'], 'cover.png', { type: 'image/png' }))
		request.mockResolvedValue(Response.json({}))

		const firstOperation = operationOf(first.form, first.button)
		const secondOperation = operationOf(second.form, second.button)
		const sent = firstOperation && submitConfirmed(firstOperation)
		const other = secondOperation && (await submitConfirmed(secondOperation))

		choose(second.form.querySelector('input[type="file"]'), cover)

		const sameFile = operationOf(second.form, second.button)
		const again = sameFile && (await submitConfirmed(sameFile))

		answer.resolve(Response.json({}))
		await sent

		expect(other?.ok).toBe(true)
		expect(again).toBeUndefined()
		expect(request).toHaveBeenCalledTimes(2)
	})

	it.each([
		['/#removed', true],
		['#removed', true],
		['#', true],
		['/#', true],
		['/', false],
		['http://octarr.test/', false],
		['/?#removed', false],
		['/?page=2#removed', false],
		['/downloads#removed', false],
		['https://elsewhere.test/#removed', false],
	])('takes %s for this document: %p', (address, same) => {
		const isSame = isSameDocument(address)

		expect(isSame).toBe(same)
	})

	it('frees an operation whose answer only moves to a place on this page', async () => {
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(
			Response.json({ redirect: '#removed' }),
		)

		const { form, button } = mountAction()

		form.setAttribute('action', '/downloads/remove?case=same-document')

		const operation = operationOf(form, button)
		const first = operation && (await submitConfirmed(operation))
		const second = operation && (await submitConfirmed(operation))

		expect(first?.redirect).toBe('http://octarr.test/#removed')
		expect(second?.ok).toBe(true)
		expect(request).toHaveBeenCalledTimes(2)
	})
})
