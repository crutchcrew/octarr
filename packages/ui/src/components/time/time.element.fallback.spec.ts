import { afterEach, describe, expect, it, jest } from 'bun:test'

import { freeze, mount, NOW, settle } from './time.testing'

describe('oc-time without a time', () => {
	afterEach(() => {
		document.body.replaceChildren()
		jest.useRealTimers()
	})

	it('shows the value itself once it is no date, in place of words made for the old one', async () => {
		freeze()

		const time = mount(180_000)

		time.setAttribute('datetime', 'next Tuesday')
		await settle()

		expect(time.textContent).toBe('next Tuesday')
		expect(time.hasAttribute('title')).toBe(false)
	})

	it('keeps up with a value that is no date and changes to another', async () => {
		freeze()

		const time = mount(180_000)

		time.setAttribute('datetime', 'next Tuesday')
		await settle()
		time.setAttribute('datetime', 'when the queue is empty')
		await settle()

		const second = time.textContent

		time.removeAttribute('datetime')
		await settle()

		expect(second).toBe('when the queue is empty')
		expect(time.textContent).toBe('Unknown time')
	})

	it('leaves the server’s own text for a value that is no date, whatever the value becomes', async () => {
		freeze()

		const time = mount(180_000)

		time.setAttribute('datetime', 'next Tuesday')
		await settle()
		time.textContent = 'Not yet'
		await settle()
		time.setAttribute('datetime', 'when the queue is empty')
		await settle()

		expect(time.textContent).toBe('Not yet')
	})

	it('says the time is unknown once its value is gone, and reads a new one again', async () => {
		freeze()

		const time = mount(180_000)

		time.removeAttribute('datetime')
		await settle()

		const gone = time.textContent

		time.setAttribute('datetime', new Date(NOW - 7_200_000).toISOString())
		await settle()

		expect(gone).toBe('Unknown time')
		expect(time.textContent).toBe('2 hours ago')
	})

	it('leaves markup the server put in place of its own text, though it says the same', async () => {
		freeze()

		const time = mount(180_000)

		time.setAttribute('datetime', 'next Tuesday')
		await settle()
		// A region fetched again brings the same words, as markup of its own
		time.replaceChildren(document.createTextNode('next Tuesday'))
		await settle()

		const served = time.firstChild

		time.setAttribute('datetime', 'when the queue is empty')
		await settle()

		expect(time.textContent).toBe('next Tuesday')
		expect(time.firstChild).toBe(served)
	})
})
