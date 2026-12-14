import { afterEach, describe, expect, it, spyOn } from 'bun:test'

import {
	createTable,
	mountTable,
	selectOf,
	settle,
	tieByFormAttribute,
} from './mapping-table.testing'

describe('oc-mapping-table and the rest of the page', () => {
	afterEach(() => {
		document.body.replaceChildren()
	})

	it('ties itself to no form when its `form` attribute is empty', () => {
		const { form, approve } = mountTable([])
		const host = createTable([])

		host.setAttribute('form', '')
		form.querySelector('oc-mapping-table')?.remove()

		const before = approve.disabled

		form.prepend(host)

		expect(before).toBe(false)
		expect(() => host.update()).not.toThrow()
		expect(approve.disabled).toBe(false)
	})

	it('lets go of an outside submit input that stops being one', async () => {
		const { host, form } = mountTable([{ id: 'a', proposed: 'skip' }])
		const outside = document.createElement('input')

		form.id = 'decision'
		tieByFormAttribute(form)
		outside.type = 'submit'
		outside.setAttribute('form', 'decision')
		document.body.append(outside)
		host.update()
		await settle()

		const held = outside.disabled

		outside.type = 'text'
		await settle()

		expect(held).toBe(true)
		expect(outside.disabled).toBe(false)
	})

	it('passes over buttons and forms it has nothing to do with', async () => {
		const { host } = mountTable([{ id: 'a', proposed: '101' }])

		await settle()

		const update = spyOn(host, 'update')
		const unrelated = document.createElement('form')

		unrelated.innerHTML = '<button type="submit">Search</button><input name="query">'
		document.body.append(unrelated)
		unrelated.querySelector('button')?.setAttribute('type', 'button')
		await settle()

		expect(update).not.toHaveBeenCalled()
	})

	it('hears the buttons of its own form all the same', async () => {
		const { host, form } = mountTable([{ id: 'a', proposed: 'skip' }])
		const added = document.createElement('button')

		await settle()
		added.type = 'submit'
		form.append(added)
		await settle()

		expect(selectOf(host, 'a').value).toBe('skip')
		expect(added.disabled).toBe(true)
	})

	it('watches the page with one observer for every table, gone with the last', () => {
		const observe = spyOn(MutationObserver.prototype, 'observe')
		const disconnect = spyOn(MutationObserver.prototype, 'disconnect')

		function onPage(): number {
			return observe.mock.calls.filter(([target]) => target === document).length
		}

		try {
			const first = mountTable([{ id: 'a', proposed: '101' }])
			const second = createTable([{ id: 'b', proposed: '102' }], 'n')

			first.form.append(second)

			const together = onPage()

			disconnect.mockClear()
			second.remove()

			const oneLeft = disconnect.mock.calls.length

			first.host.remove()

			const gone = disconnect.mock.calls.length - oneLeft

			first.form.append(createTable([{ id: 'c', proposed: '101' }], 'o'))

			expect(together).toBe(1)
			// The table that left stops its own watcher only
			expect(oneLeft).toBe(1)
			expect(gone).toBe(2)
			expect(onPage()).toBe(2)
		} finally {
			observe.mockRestore()
			disconnect.mockRestore()
		}
	})
})
