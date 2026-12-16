import { afterEach, describe, expect, it, jest, mock } from 'bun:test'

import { addressOf, fakeServer, fragment, mountLive, setVisibility, settle } from './live.testing'

describe('oc-live', () => {
	afterEach(() => {
		document.body.replaceChildren()
		document.head.replaceChildren()
		setVisibility('visible')
		jest.useRealTimers()
		mock.restore()
	})

	it('shares one stream with all the regions of a page, and ends it with the last', () => {
		const server = fakeServer()
		const first = mountLive('<p>One</p>')
		const second = mountLive('<p>Two</p>')

		first.remove()

		const afterFirst = server.streams[0]?.closed

		second.remove()

		expect(server.streams).toHaveLength(1)
		expect(afterFirst).toBe(false)
		expect(server.streams[0]?.closed).toBe(true)
	})

	it('takes no stream of its own: the page’s stream is the only one', () => {
		const server = fakeServer()

		mountLive('<p>One</p>', { stream: '/events/mine' })

		expect(server.streams.map((stream) => stream.url)).toEqual(['http://octarr.test/api/v1/events'])
	})

	it('hears a topic by a dotted prefix, any of several, and nothing else', async () => {
		const server = fakeServer()

		mountLive('<p>Old</p>', { topic: 'healer  downloads.queue' })
		server.streams[0]?.open()
		server.streams[0]?.change('heal', 'downloads', 'library.scans')
		await settle()

		const unheard = server.fragments.mock.calls.length

		server.streams[0]?.change('library', 'healer.incidents')
		await settle()

		expect(unheard).toBe(0)
		expect(server.fragments).toHaveBeenCalledTimes(1)
	})

	it('shows itself offline while the stream is down', async () => {
		jest.useFakeTimers()

		const server = fakeServer()
		const live = mountLive('<p>Old</p>')
		const connecting = live.dataset.state

		server.streams[0]?.fail()
		await settle()

		const down = live.dataset.state

		jest.advanceTimersByTime(1000)
		server.streams[1]?.open()
		await settle()

		expect(connecting).toBe('idle')
		expect(down).toBe('offline')
		expect(live.dataset.state).toBe('idle')
	})

	it('fetches once after the stream came back, on every region', async () => {
		jest.useFakeTimers()

		const server = fakeServer()

		mountLive('<p>One</p>', { src: '/one' })
		mountLive('<p>Two</p>', { src: '/two' })
		server.streams[0]?.open()
		await settle()

		const onFirstOpen = server.fragments.mock.calls.length

		server.streams[0]?.fail()
		await settle()
		jest.advanceTimersByTime(1000)
		server.streams[1]?.open()
		await settle()

		expect(onFirstOpen).toBe(0)
		expect(server.fragments.mock.calls.map(([url]) => addressOf(url))).toEqual([
			'http://octarr.test/one',
			'http://octarr.test/two',
		])
	})

	it.each([401, 403])('goes stale for good when the stream answers %d', async (status) => {
		jest.useFakeTimers()

		const server = fakeServer()
		const live = mountLive('<p>Old</p>')

		server.streams[0]?.refuse(status)
		await settle()
		jest.advanceTimersByTime(120_000)
		live.refresh()

		expect(live.dataset.state).toBe('stale')
		expect(live.innerHTML).toBe('<p>Old</p>')
		expect(server.streams).toHaveLength(1)
		expect(server.fragments).not.toHaveBeenCalled()
	})

	it('answers a burst of changes with one fetch on its way and one more after', async () => {
		const server = fakeServer()
		const first = Promise.withResolvers<Response>()
		const second = Promise.withResolvers<Response>()

		server.fragments.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise)

		const live = mountLive('<p>Old</p>')

		server.streams[0]?.open()
		server.streams[0]?.change('downloads')
		server.streams[0]?.change('downloads')
		server.streams[0]?.change('downloads')
		server.streams[0]?.change('downloads')
		await settle()

		const onTheWay = server.fragments.mock.calls.length

		first.resolve(fragment('<p>First</p>'))
		await settle()

		const queued = server.fragments.mock.calls.length

		second.resolve(fragment('<p>Second</p>'))
		await settle()

		expect(onTheWay).toBe(1)
		expect(queued).toBe(2)
		expect(server.fragments).toHaveBeenCalledTimes(2)
		expect(live.innerHTML).toBe('<p>Second</p>')
	})

	it('fetches nothing while the page is hidden, and once when it shows again', async () => {
		const server = fakeServer()

		mountLive('<p>Old</p>')
		server.streams[0]?.open()
		setVisibility('hidden')
		server.streams[0]?.change('downloads')
		server.streams[0]?.change('downloads')
		await settle()

		const hidden = server.fragments.mock.calls.length

		setVisibility('visible')
		setVisibility('visible')

		expect(hidden).toBe(0)
		expect(server.fragments).toHaveBeenCalledTimes(1)
	})

	it('fetches nothing as the page shows again if nothing changed meanwhile', async () => {
		const server = fakeServer()

		mountLive('<p>Old</p>')
		server.streams[0]?.open()
		await settle()
		setVisibility('hidden')
		setVisibility('visible')

		expect(server.fragments).not.toHaveBeenCalled()
	})

	it('fetches at once when an action inside it is done', () => {
		const server = fakeServer()
		const live = mountLive('<p><button>Remove</button></p>')

		live
			.querySelector('button')
			?.dispatchEvent(new CustomEvent('oc-confirm-action:done', { bubbles: true }))

		expect(server.fragments).toHaveBeenCalledTimes(1)
	})

	it('is defined once, however often its module is asked for', async () => {
		const defined = customElements.get('oc-live')

		await import('./live.element')

		expect(customElements.get('oc-live')).toBe(defined)
	})
})
