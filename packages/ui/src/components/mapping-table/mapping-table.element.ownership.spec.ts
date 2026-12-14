import { afterEach, describe, expect, it, mock, spyOn } from 'bun:test'

import { choose, createTable, mountTable, selectOf, settle } from './mapping-table.testing'

describe('oc-mapping-table and what it holds', () => {
	afterEach(() => {
		document.body.replaceChildren()
	})

	it('leaves a button disabled that was disabled before it', () => {
		const { host, approve } = mountTable(
			[
				{ id: 'a', proposed: '101' },
				{ id: 'b', proposed: '101' },
			],
			{ disabled: true },
		)

		choose(selectOf(host, 'b'), '102')

		const resolved = approve.disabled

		choose(selectOf(host, 'b'), '101')
		host.remove()

		expect(resolved).toBe(true)
		expect(approve.disabled).toBe(true)
	})

	it('keeps a shared button disabled until every table lets go of it', () => {
		const { host, form, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '101' },
		])

		const other = createTable(
			[
				{ id: 'a', proposed: '102' },
				{ id: 'b', proposed: '102' },
			],
			'n',
		)

		form.prepend(other)
		choose(selectOf(host, 'b'), '103')

		const oneLeft = approve.disabled

		other.remove()

		expect(oneLeft).toBe(true)
		expect(approve.disabled).toBe(false)
	})

	it('lets go only of its own hold as it leaves', () => {
		const { host, form, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '101' },
		])

		const other = createTable([{ id: 'c', proposed: 'skip' }], 'n')

		form.prepend(other)
		host.remove()

		expect(approve.disabled).toBe(true)
	})

	it('never touches `aria-disabled`, which the confirmed action owns', () => {
		const { host, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		choose(selectOf(host, 'b'), '101')

		const conflicting = approve.getAttribute('aria-disabled')

		approve.setAttribute('aria-disabled', 'true')
		choose(selectOf(host, 'b'), '102')

		expect(conflicting).toBeNull()
		expect(approve.getAttribute('aria-disabled')).toBe('true')
		expect(approve.disabled).toBe(false)
	})

	it('clears the error of a select that leaves the table', () => {
		const { host } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '101' },
		])

		const b = selectOf(host, 'b')
		const before = b.validity.valid

		b.closest('tr')?.remove()
		host.update()

		expect(before).toBe(false)
		expect(b.validity.valid).toBe(true)
	})

	it('clears its errors as it leaves the page', () => {
		const { host } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '101' },
		])

		host.remove()

		expect(selectOf(host, 'a').validity.valid).toBe(true)
		expect(selectOf(host, 'b').validity.valid).toBe(true)
	})

	it('moves its hold when `approve` names other buttons', () => {
		const { host, approve } = mountTable([{ id: 'a', proposed: 'skip' }])
		const named = document.createElement('button')

		named.id = 'elsewhere'
		document.body.append(named)

		const before = approve.disabled

		host.setAttribute('approve', 'elsewhere')

		expect(before).toBe(true)
		expect(approve.disabled).toBe(false)
		expect(named.disabled).toBe(true)
	})

	it('holds a submit button a swap puts into its form', async () => {
		const { host, form, approve } = mountTable([{ id: 'a', proposed: 'skip' }])
		const swapped = document.createElement('button')

		swapped.type = 'submit'
		approve.replaceWith(swapped)
		await settle()

		expect(host.isConnected).toBe(true)
		expect(swapped.disabled).toBe(true)
		expect(form.contains(approve)).toBe(false)
	})

	it('follows a select to the form its `form` attribute names, and keeps its own', async () => {
		const { host, approve } = mountTable([{ id: 'a', proposed: 'skip' }])
		const elsewhere = document.createElement('form')
		const button = document.createElement('button')

		elsewhere.id = 'elsewhere'
		button.type = 'submit'
		elsewhere.append(button)
		document.body.append(elsewhere)

		const select = selectOf(host, 'a')

		// Happy DOM does not tie a control to the form its `form` attribute names, as a browser does
		Object.defineProperty(select, 'form', { configurable: true, get: () => elsewhere })
		select.setAttribute('form', 'elsewhere')
		await settle()

		// The table still sits in its first form, which it answers for too
		expect(approve.disabled).toBe(true)
		expect(button.disabled).toBe(true)
	})

	it('finds a named button that a live region put on the page later', () => {
		const { host } = mountTable([{ id: 'a', proposed: 'skip' }])
		const region = document.createElement('div')

		host.setAttribute('approve', 'late')
		region.innerHTML = '<button id="late">Approve</button>'
		document.body.append(region)
		region.dispatchEvent(new CustomEvent('oc-live:updated', { bubbles: true }))

		expect(document.querySelector<HTMLButtonElement>('#late')?.disabled).toBe(true)
	})

	it('holds an `<input type="submit">` like a button', () => {
		const { host, form } = mountTable([{ id: 'a', proposed: '101' }])
		const input = document.createElement('input')

		input.type = 'submit'
		form.append(input)
		choose(selectOf(host, 'a'), 'skip')

		expect(input.disabled).toBe(true)
	})

	it('holds a submit with nothing mapped, from a button it does not govern', () => {
		const { host, form } = mountTable([{ id: 'a', proposed: '101' }])
		const other = document.createElement('button')
		const sent = mock()

		other.type = 'submit'
		other.id = 'other'
		form.append(other)
		host.setAttribute('approve', 'nothing-here')
		choose(selectOf(host, 'a'), 'skip')
		form.addEventListener('submit', (event) => {
			event.preventDefault()
			sent()
		})
		form.requestSubmit(other)

		expect(sent).not.toHaveBeenCalled()
	})

	it('lets a `formnovalidate` button send, as one that turns the decision down', () => {
		const { host, form } = mountTable([{ id: 'a', proposed: 'skip' }])
		const deny = document.createElement('button')
		const sent = mock()

		deny.type = 'submit'
		deny.formNoValidate = true
		host.setAttribute('approve', 'nothing-here')
		form.append(deny)
		form.addEventListener('submit', (event) => {
			event.preventDefault()
			sent()
		})
		form.requestSubmit(deny)

		expect(sent).toHaveBeenCalledTimes(1)
	})

	it('drops a check queued by a reset once it has left the page', async () => {
		const { host, form } = mountTable([{ id: 'a', proposed: '101' }])
		const update = spyOn(host, 'update')

		form.reset()
		host.remove()
		await settle()

		expect(update).not.toHaveBeenCalled()
	})

	it('passes over its own writes', async () => {
		const { host } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		await settle()

		const update = spyOn(host, 'update')

		choose(selectOf(host, 'b'), '101')
		await settle()

		expect(update).toHaveBeenCalledTimes(1)
	})

	it('marks an option whose list of episodes cannot be read, and holds approval', () => {
		const { host, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		const b = selectOf(host, 'b')

		choose(b, 'empty')

		const empty = [b.getAttribute('aria-invalid'), b.validity.valid, approve.disabled]

		choose(b, 'garbled')

		expect(empty).toEqual(['true', false, true])
		expect(b.getAttribute('aria-invalid')).toBe('true')
		expect(b.closest('tr')?.dataset.conflict).toBe('')
		expect(approve.disabled).toBe(true)
	})

	it('shows its reset button only once it upgrades', () => {
		const host = createTable([{ id: 'a', proposed: '101' }])
		const reset = host.querySelector<HTMLButtonElement>('[data-mapping-reset]')
		const before = reset?.hidden

		document.body.append(host)

		expect(before).toBe(true)
		expect(reset?.type).toBe('button')
		expect(reset?.hidden).toBe(false)
	})
})
