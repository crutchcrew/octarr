import { afterEach, describe, expect, it, jest, mock } from 'bun:test'

import { subscribe } from './live.client'
import { forgetPage } from './live.page'
import { fakeListener, fakeServer, mountLive, settle } from './live.testing'

describe('live page stream', () => {
	afterEach(() => {
		document.body.replaceChildren()
		document.head.replaceChildren()
		jest.useRealTimers()
		mock.restore()
	})

	it('keeps the address it read for regions that join after the last one left', () => {
		const server = fakeServer()

		document.head.innerHTML = '<meta name="oc-live-stream" content="/first/events">'
		subscribe(fakeListener())()
		document.head.innerHTML = '<meta name="oc-live-stream" content="/moved/events">'

		const leave = subscribe(fakeListener())

		leave()

		expect(server.streams.map((stream) => stream.url)).toEqual([
			'http://octarr.test/first/events',
			'http://octarr.test/first/events',
		])
	})

	it('stays ended for a listener that joins after every other one left', async () => {
		jest.useFakeTimers()

		const server = fakeServer()

		const leaveFirst = subscribe(fakeListener())

		server.streams[0]?.refuse(401)
		await settle()
		leaveFirst()

		const late = fakeListener()
		const leave = subscribe(late)

		jest.advanceTimersByTime(120_000)
		leave()

		expect(late.status.mock.calls).toEqual([['ended']])
		expect(server.streams).toHaveLength(1)
	})

	it('shows a region that mounts after the session ended stale, and asks nothing', async () => {
		const server = fakeServer()
		const first = mountLive('<p>One</p>')

		server.streams[0]?.refuse(403)
		await settle()
		first.remove()

		const late = mountLive('<p>Two</p>')

		late.refresh()

		expect(late.dataset.state).toBe('stale')
		expect(server.streams).toHaveLength(1)
		expect(server.fragments).not.toHaveBeenCalled()
	})

	it('keeps another document’s stream apart from the page’s, and asks nothing without a window', async () => {
		const server = fakeServer()
		const other = document.implementation.createHTMLDocument('Moved')
		const listener = fakeListener()

		const leavePage = subscribe(fakeListener())

		server.streams[0]?.refuse(401)
		await settle()

		const leaveOther = subscribe(listener, other)

		leaveOther()
		leavePage()
		forgetPage(other)

		expect(listener.status.mock.calls).toEqual([['offline']])
		expect(server.streams).toHaveLength(1)
	})

	it('reads another document’s own meta, and holds a stream of its own for it', () => {
		const server = fakeServer()
		const other = document.implementation.createHTMLDocument('Another window')

		// A document of another window, as the page would be in a frame
		Object.defineProperty(other, 'defaultView', { value: globalThis.window })
		Object.defineProperty(other, 'readyState', { value: 'complete' })
		document.head.innerHTML = '<meta name="oc-live-stream" content="/page/events">'
		other.head.innerHTML = '<meta name="oc-live-stream" content="/other/events">'

		const leavePage = subscribe(fakeListener())
		const leaveOther = subscribe(fakeListener(), other)

		leaveOther()

		const pageStream = server.streams[0]?.closed

		leavePage()
		forgetPage(other)

		expect(server.streams.map((stream) => stream.url)).toEqual([
			'http://octarr.test/page/events',
			'http://octarr.test/other/events',
		])
		expect(pageStream).toBe(false)
	})
})
