import { afterEach, describe, expect, it, mock } from 'bun:test'

import {
	choose,
	createTable,
	mountTable,
	selectOf,
	settle,
	tieByFormAttribute,
} from './mapping-table.testing'

/* Catches what the form would send, so nothing navigates. */
function catchSubmit(form: HTMLFormElement): ReturnType<typeof mock> {
	const sent = mock()

	form.addEventListener('submit', (event) => {
		event.preventDefault()
		sent()
	})

	return sent
}

describe('oc-mapping-table and the forms around it', () => {
	afterEach(() => {
		document.body.replaceChildren()
	})

	it('leaves a `formnovalidate` button free when `approve` is not set', () => {
		const { host, form, approve } = mountTable([{ id: 'a', proposed: '101' }])
		const deny = document.createElement('button')

		deny.type = 'submit'
		deny.formNoValidate = true
		form.append(deny)
		choose(selectOf(host, 'a'), 'skip')

		const sent = catchSubmit(form)

		deny.click()

		expect(approve.disabled).toBe(true)
		expect(deny.disabled).toBe(false)
		expect(sent).toHaveBeenCalledTimes(1)
	})

	it('holds the form around a table with no row at all', () => {
		const { form, approve } = mountTable([])
		const sent = catchSubmit(form)

		form.requestSubmit()

		expect(approve.disabled).toBe(true)
		expect(sent).not.toHaveBeenCalled()
	})

	it('holds the form its `form` attribute names, with no row to tie it', () => {
		const elsewhere = document.createElement('form')
		const button = document.createElement('button')
		const host = createTable([])

		elsewhere.id = 'decision'
		button.type = 'submit'
		elsewhere.append(button)
		host.setAttribute('form', 'decision')
		document.body.append(elsewhere, host)

		const sent = catchSubmit(elsewhere)

		elsewhere.requestSubmit()

		expect(button.disabled).toBe(true)
		expect(sent).not.toHaveBeenCalled()
	})

	it('holds the form once a swap takes every row away', async () => {
		const { host, approve } = mountTable([{ id: 'a', proposed: '101' }])
		const before = approve.disabled

		host.querySelector('tbody')?.replaceChildren()
		await settle()

		expect(before).toBe(false)
		expect(approve.disabled).toBe(true)
	})

	it('holds a submit button outside the form that its `form` attribute ties to it', async () => {
		const { host, form } = mountTable([{ id: 'a', proposed: 'skip' }])

		form.id = 'decision'
		tieByFormAttribute(form)
		host.update()

		const outside = document.createElement('button')

		outside.type = 'submit'
		outside.setAttribute('form', 'decision')
		document.body.append(outside)
		await settle()

		const held = outside.disabled

		outside.type = 'button'
		await settle()

		expect(held).toBe(true)
		expect(outside.disabled).toBe(false)
	})

	it('lets go of an outside button whose `form` attribute moves it to another form', async () => {
		const { host, form } = mountTable([{ id: 'a', proposed: 'skip' }])
		const outside = document.createElement('button')

		form.id = 'decision'
		tieByFormAttribute(form)
		outside.type = 'submit'
		outside.setAttribute('form', 'decision')
		document.body.append(outside)
		host.update()

		const held = outside.disabled

		outside.setAttribute('form', 'another')
		await settle()

		expect(held).toBe(true)
		expect(outside.disabled).toBe(false)
	})

	it('keeps the error another table gave a select it moved to', () => {
		const { host, form } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '101' },
		])

		const other = createTable([{ id: 'c', proposed: '101' }], 'n')

		form.append(other)

		const moved = selectOf(host, 'b')
		const row = moved.closest('tr')

		if (row !== null) {
			other.querySelector('tbody')?.append(row)
		}

		// The table it went to looks first, then the table it left
		other.update()
		host.update()

		expect(moved.getAttribute('aria-invalid')).toBe('true')
		expect(moved.validity.valid).toBe(false)
	})

	it('shows a reset button that a swap puts in', async () => {
		const { host } = mountTable([{ id: 'a', proposed: '101' }])
		const swapped = document.createElement('button')

		swapped.type = 'button'
		swapped.hidden = true
		swapped.dataset.mappingReset = ''
		host.querySelector('[data-mapping-reset]')?.replaceWith(swapped)
		await settle()

		expect(swapped.hidden).toBe(false)
	})
})
