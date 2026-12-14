import { afterEach, describe, expect, it, spyOn } from 'bun:test'

import { mountTable, selectOf, settle } from './mapping-table.testing'

describe('oc-mapping-table and the document it is in', () => {
	afterEach(() => {
		document.body.replaceChildren()
	})

	it('hears a form that comes later, which one of its selects names', async () => {
		const { host } = mountTable([{ id: 'a', proposed: 'skip' }])
		const select = selectOf(host, 'a')

		// Happy DOM does not tie a control to the form its `form` attribute names, as a browser does
		Object.defineProperty(select, 'form', {
			configurable: true,
			get: (): HTMLFormElement | null => document.querySelector<HTMLFormElement>('#later'),
		})
		select.setAttribute('form', 'later')
		await settle()

		const later = document.createElement('form')

		later.id = 'later'
		later.innerHTML = '<button type="submit">Approve</button>'
		document.body.append(later)
		await settle()

		expect(later.querySelector('button')?.disabled).toBe(true)
	})

	it('takes down what it set up on the document it leaves for another', () => {
		const { host } = mountTable([{ id: 'a', proposed: '101' }])
		const other = document.implementation.createHTMLDocument('elsewhere')
		const removed = spyOn(document, 'removeEventListener')

		// A browser runs the callback once the adoption has given the element its new owner, where
		// Happy DOM runs it before: the owner is changed first here, as in a browser
		Object.defineProperty(host, 'ownerDocument', { configurable: true, get: () => other })

		try {
			host.remove()

			const types = removed.mock.calls.map(([type]) => type)

			expect(types).toContain('submit')
			expect(types).toContain('reset')
			expect(types).toContain('oc-live:updated')
		} finally {
			removed.mockRestore()
		}
	})
})
