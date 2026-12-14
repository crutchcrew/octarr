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
