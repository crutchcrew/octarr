import { afterEach, describe, expect, it, jest, mock, spyOn } from 'bun:test'

import { fakeServer, fragment, mountLive, setVisibility, settle } from './live.testing'

describe('oc-live fetch', () => {
	afterEach(() => {
		document.body.replaceChildren()
		setVisibility('visible')
		jest.useRealTimers()
		mock.restore()
	})

	it('swaps nothing in while the page is hidden, and fetches once for all of it as it shows', async () => {
		const server = fakeServer()
		const answer = Promise.withResolvers<Response>()
		const updated = mock<(event: Event) => void>()

		server.fragments
			.mockReturnValueOnce(answer.promise)
			.mockResolvedValueOnce(fragment('<p>Newest</p>'))

		const live = mountLive('<p>Old</p>', { announce: 'The downloads changed' })

		live.addEventListener('oc-live:updated', updated)
		server.streams[0]?.open()
		server.streams[0]?.change('downloads')
		await settle()
		setVisibility('hidden')
		server.streams[0]?.change('downloads')
		server.streams[0]?.change('downloads')
		answer.resolve(fragment('<p>New</p>'))
		await settle()

		const hidden = [live.innerHTML, updated.mock.calls.length, live.dataset.state]
		const said = document.querySelector('[data-oc-live-announcer]')

		setVisibility('visible')
		await settle()

		expect(hidden).toEqual(['<p>Old</p>', 0, 'idle'])
		expect(said).toBeNull()
		expect(server.fragments).toHaveBeenCalledTimes(2)
		expect(live.innerHTML).toBe('<p>Newest</p>')
	})

	it('waits for nothing once it is off the page, and fetches anew when it is back', async () => {
		const server = fakeServer()
		const first = Promise.withResolvers<Response>()

		server.fragments
			.mockReturnValueOnce(first.promise)
			.mockResolvedValueOnce(fragment('<p>Second</p>'))

		const live = mountLive('<p>Old</p>')

		live.refresh()
		live.remove()

		const away = [live.dataset.state, live.hasAttribute('aria-busy')]
		const given = server.fragments.mock.calls[0]?.[1]?.signal?.aborted

		document.body.append(live)
		live.refresh()
		first.resolve(fragment('<p>First</p>'))
		await settle()

		expect(away).toEqual(['idle', false])
		expect(given).toBe(true)
		expect(server.fragments).toHaveBeenCalledTimes(2)
		expect(live.innerHTML).toBe('<p>Second</p>')
		expect(live.dataset.state).toBe('idle')
	})

	it('gives up a fetch that takes too long, and then fetches what is owed', async () => {
		jest.useFakeTimers()

		const server = fakeServer()

		server.fragments
			.mockReturnValueOnce(Promise.withResolvers<Response>().promise)
			.mockResolvedValueOnce(fragment('<p>New</p>'))

		const live = mountLive('<p>Old</p>')

		live.refresh()
		live.refresh()
		jest.advanceTimersByTime(19_999)

		const waiting = [live.dataset.state, live.getAttribute('aria-busy')]

		jest.advanceTimersByTime(1)

		const givenUp = server.fragments.mock.calls[0]?.[1]?.signal?.aborted

		await settle()

		expect(waiting).toEqual(['refreshing', 'true'])
		expect(givenUp).toBe(true)
		expect(server.fragments).toHaveBeenCalledTimes(2)
		expect(live.innerHTML).toBe('<p>New</p>')
		expect(live.dataset.state).toBe('idle')
		expect(live.hasAttribute('aria-busy')).toBe(false)
	})

	it('comes out of a swap that throws marked stale, and fetches on', async () => {
		const server = fakeServer()

		server.fragments
			.mockResolvedValueOnce(fragment('<p>New</p>'))
			.mockResolvedValueOnce(fragment('<p>Newer</p>'))

		const live = mountLive('<p>Old</p>')

		spyOn(live, 'dispatchEvent').mockImplementationOnce(() => {
			throw new Error('A listener broke')
		})
		live.refresh()
		await settle()

		const broken = [live.dataset.state, live.hasAttribute('aria-busy')]

		live.refresh()
		await settle()

		expect(broken).toEqual(['stale', false])
		expect(live.innerHTML).toBe('<p>Newer</p>')
		expect(live.dataset.state).toBe('idle')
	})
})
