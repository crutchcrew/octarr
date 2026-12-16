import { afterEach, describe, expect, it, spyOn } from 'bun:test'

import {
	choose,
	mountTable,
	selectOf,
	settle,
	showProposals,
	summaryOf,
	tableMarkup,
} from './mapping-table.testing'

describe('oc-mapping-table', () => {
	afterEach(() => {
		document.body.replaceChildren()
	})

	it('leaves the server’s rows as they are when the proposal holds', () => {
		const { host, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		const select = selectOf(host, 'a')

		expect(select.hasAttribute('aria-invalid')).toBe(false)
		expect(select.hasAttribute('aria-describedby')).toBe(false)
		expect(host.querySelector('[data-conflict]')).toBeNull()
		expect(host.querySelector('[data-dirty]')).toBeNull()
		expect(summaryOf(host)).toBe('2 mapped, 0 skipped.')
		expect(approve.disabled).toBe(false)
		expect(approve.hasAttribute('aria-disabled')).toBe(false)
	})

	it('marks both files when one is moved onto the other’s episode', () => {
		const { host, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		const a = selectOf(host, 'a')
		const b = selectOf(host, 'b')

		choose(b, '101')

		expect(a.getAttribute('aria-invalid')).toBe('true')
		expect(b.getAttribute('aria-invalid')).toBe('true')
		expect(b.getAttribute('aria-describedby')).toBe('m-b-conflict')
		expect(host.querySelector<HTMLElement>('#m-b-conflict')?.hidden).toBe(false)
		expect(b.closest('tr')?.dataset.conflict !== undefined).toBe(true)
		expect(b.closest('tr')?.dataset.dirty !== undefined).toBe(true)
		expect(a.closest('tr')?.dataset.dirty !== undefined).toBe(false)
		expect(host.dataset.conflict !== undefined).toBe(true)
		expect(host.dataset.dirty !== undefined).toBe(true)
		expect(summaryOf(host)).toStartWith('2 mapped, 0 skipped, 2 in conflict, 1 changed.')
		expect(approve.disabled).toBe(true)
		expect(approve.hasAttribute('aria-disabled')).toBe(false)
		expect(b.validity.valid).toBe(false)
	})

	it('catches an episode shared with a multi-episode choice', () => {
		const { host, approve } = mountTable([
			{ id: 'a', proposed: '103+104' },
			{ id: 'b', proposed: '102' },
		])

		const b = selectOf(host, 'b')

		choose(b, '103')

		expect(selectOf(host, 'a').getAttribute('aria-invalid')).toBe('true')
		expect(b.getAttribute('aria-invalid')).toBe('true')
		expect(approve.disabled).toBe(true)
	})

	it('clears the marks once the conflict is resolved', () => {
		const { host, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		const a = selectOf(host, 'a')
		const b = selectOf(host, 'b')

		choose(b, '101')
		choose(a, 'skip')

		expect(a.hasAttribute('aria-invalid')).toBe(false)
		expect(b.hasAttribute('aria-invalid')).toBe(false)
		expect(b.hasAttribute('aria-describedby')).toBe(false)
		expect(host.querySelector<HTMLElement>('#m-b-conflict')?.hidden).toBe(true)
		expect(host.querySelector('tr[data-conflict]')).toBeNull()
		expect(host.dataset.conflict !== undefined).toBe(false)
		expect(summaryOf(host)).toBe('1 mapped, 1 skipped, 2 changed.')
		expect(approve.disabled).toBe(false)
		expect(approve.hasAttribute('aria-disabled')).toBe(false)
		expect(b.validity.valid).toBe(true)
	})

	it('keeps a description the server gave the select beside the conflict', () => {
		const { host } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		const b = selectOf(host, 'b')

		b.setAttribute('aria-describedby', 'm-b-note')
		choose(b, '101')

		const during = b.getAttribute('aria-describedby')

		choose(b, '102')

		expect(during).toBe('m-b-note m-b-conflict')
		expect(b.getAttribute('aria-describedby')).toBe('m-b-note')
	})

	it('disables approving while nothing is mapped', () => {
		const { host, approve } = mountTable([{ id: 'a', proposed: '101' }])

		choose(selectOf(host, 'a'), 'skip')

		const skipped = approve.disabled

		choose(selectOf(host, 'a'), '102')

		expect(skipped).toBe(true)
		expect(summaryOf(host)).toBe('1 mapped, 0 skipped, 1 changed.')
		expect(approve.disabled).toBe(false)
	})

	it('disables approving from the start when the proposal conflicts', () => {
		const { approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '101' },
		])

		expect(approve.disabled).toBe(true)
		expect(approve.hasAttribute('aria-disabled')).toBe(false)
	})

	it('goes back to the proposal from its reset button, and leaves the rest of the form', () => {
		const { host, form, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		const other = document.createElement('input')

		other.name = 'note'
		form.append(other)
		choose(selectOf(host, 'b'), '101')
		other.value = 'kept'
		host.querySelector<HTMLButtonElement>('[data-mapping-reset]')?.click()

		expect(selectOf(host, 'a').value).toBe('101')
		expect(selectOf(host, 'b').value).toBe('102')
		expect(other.value).toBe('kept')
		expect(host.querySelector('[data-dirty], [data-conflict]')).toBeNull()
		expect(host.dataset.dirty !== undefined).toBe(false)
		expect(summaryOf(host)).toBe('2 mapped, 0 skipped.')
		expect(approve.disabled).toBe(false)
	})

	it('checks again after the form it sits in is reset', async () => {
		const { host, form, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		choose(selectOf(host, 'b'), '101')
		form.reset()
		await settle()

		expect(selectOf(host, 'b').value).toBe('102')
		expect(host.dataset.conflict !== undefined).toBe(false)
		expect(approve.disabled).toBe(false)
	})

	it('sends one field per file, as the form names it', () => {
		const { host, form } = mountTable([
			{ id: 'a', proposed: '103+104' },
			{ id: 'b', proposed: '102' },
		])

		choose(selectOf(host, 'b'), 'skip')

		expect([...new FormData(form)]).toEqual([
			['target[a]', '103+104'],
			['target[b]', 'skip'],
		])
	})

	it('governs the buttons named in `approve` instead of the form’s', () => {
		const { host, approve } = mountTable([{ id: 'a', proposed: '101' }])
		const named = document.createElement('button')

		named.id = 'elsewhere'
		document.body.append(named)
		host.setAttribute('approve', 'elsewhere')
		choose(selectOf(host, 'a'), 'skip')

		expect(named.disabled).toBe(true)
		expect(approve.disabled).toBe(false)
	})

	it('checks rows that a fetched region puts in', async () => {
		const { host, approve } = mountTable([{ id: 'a', proposed: '101' }])

		const fetched = document.createElement('div')

		fetched.innerHTML = tableMarkup([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '101' },
		])
		showProposals(fetched)
		host.replaceChildren(...fetched.childNodes)
		await settle()

		expect(selectOf(host, 'b').getAttribute('aria-invalid')).toBe('true')
		expect(approve.disabled).toBe(true)
	})

	it('listens once after being moved, and lets its buttons go when it leaves', () => {
		const { host, form, approve } = mountTable([
			{ id: 'a', proposed: '101' },
			{ id: 'b', proposed: '102' },
		])

		host.remove()
		form.prepend(host)

		const update = spyOn(host, 'update')

		choose(selectOf(host, 'b'), '101')

		const { disabled } = approve

		host.remove()

		expect(update).toHaveBeenCalledTimes(1)
		expect(disabled).toBe(true)
		expect(approve.disabled).toBe(false)
		expect(approve.hasAttribute('aria-disabled')).toBe(false)
	})

	it('hears nothing while it is off the page', () => {
		const { host } = mountTable([{ id: 'a', proposed: '101' }])

		host.remove()

		const update = spyOn(host, 'update')

		choose(selectOf(host, 'a'), 'skip')

		expect(update).not.toHaveBeenCalled()
	})

	it('leaves a button alone that it never disabled', () => {
		const { host, approve } = mountTable([{ id: 'a', proposed: '101' }])

		approve.disabled = true
		choose(selectOf(host, 'a'), '102')

		expect(approve.disabled).toBe(true)
	})

	it('is defined once, however often its module is asked for', async () => {
		const defined = customElements.get('oc-mapping-table')

		await import('./mapping-table.element')

		expect(customElements.get('oc-mapping-table')).toBe(defined)
	})
})
