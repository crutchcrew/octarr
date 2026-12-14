import { afterEach, describe, expect, it, jest, mock } from 'bun:test'

import { subscribe } from './live.client'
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
})
