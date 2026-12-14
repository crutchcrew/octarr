import { afterEach, describe, expect, it, jest, mock, spyOn } from 'bun:test'

import { backoff, parseChange, subscribe, topicMatches } from './live.client'
import { fakeListener, fakeServer, settle } from './live.testing'

function setReadyState(state: DocumentReadyState): void {
	Object.defineProperty(document, 'readyState', { configurable: true, get: () => state })
}

describe('live stream', () => {
	afterEach(() => {
		document.head.replaceChildren()
		setReadyState('complete')
		jest.useRealTimers()
		mock.restore()
	})

	it.each([
		['downloads', 'downloads', true],
		['healer', 'healer.incidents', true],
		['healer', 'healer.incidents.open', true],
		['healer.incidents', 'healer.incidents', true],
		['heal', 'healer.incidents', false],
		['healer.incidents', 'healer', false],
		['downloads', 'healer', false],
	])('a region listening to "%s" hears "%s": %p', (listened, changed, heard) => {
		const matches = topicMatches(listened, changed)

		expect(matches).toBe(heard)
	})

	it('reads the data of a change event', () => {
		const change = parseChange('{"topics": ["downloads", "healer.incidents"], "version": 123}')

		expect(change).toEqual({ topics: ['downloads', 'healer.incidents'], version: 123 })
	})

	it.each([
		['is not JSON', 'downloads'],
		['has no topics', '{"version": 1}'],
		['names a topic that is no string', '{"topics": [1]}'],
		['is not an object', '"downloads"'],
	])('reads nothing from data that %s', (_what, data) => {
		const change = parseChange(data)

		expect(change).toBeUndefined()
	})

	it('waits a second at first, doubles up to half a minute, and takes a random half off', () => {
		const random = spyOn(Math, 'random')

		random.mockReturnValue(0)

		const shortest = [backoff(0), backoff(1), backoff(4), backoff(20)]

		random.mockReturnValue(1)

		const longest = [backoff(0), backoff(1), backoff(4), backoff(20)]

		expect(shortest).toEqual([500, 1000, 8000, 15_000])
		expect(longest).toEqual([1000, 2000, 16_000, 30_000])
	})

	it('asks for the stream once for every listener, and ends the request after the last', () => {
		const server = fakeServer()
		const leaveFirst = subscribe(fakeListener())
		const leaveSecond = subscribe(fakeListener())

		leaveFirst()

		const afterFirst = server.streams[0]?.closed

		leaveSecond()

		const [stream] = server.streams

		expect(server.streams).toHaveLength(1)
		expect(stream.url).toBe('http://octarr.test/api/v1/events')
		expect(new Headers(stream.init.headers).get('Accept')).toBe('text/event-stream')
		expect(stream.init).toMatchObject({ credentials: 'same-origin', redirect: 'error' })
		expect(afterFirst).toBe(false)
		expect(server.streams[0]?.closed).toBe(true)
	})

	it('finds the stream where the page’s meta says, read as the first listener joins', () => {
		const server = fakeServer()

		document.head.innerHTML = '<meta name="oc-live-stream" content="/elsewhere/events">'

		const leaveFirst = subscribe(fakeListener())

		document.head.innerHTML = '<meta name="oc-live-stream" content="/moved/again">'

		const leaveSecond = subscribe(fakeListener())

		leaveFirst()
		leaveSecond()

		expect(server.streams.map((stream) => stream.url)).toEqual([
			'http://octarr.test/elsewhere/events',
		])
	})

	it('asks for no stream on another origin, and says it is offline', () => {
		const server = fakeServer()
		const listener = fakeListener()

		document.head.innerHTML = '<meta name="oc-live-stream" content="https://elsewhere.test/events">'

		const leave = subscribe(listener)

		leave()

		expect(server.streams).toHaveLength(0)
		expect(listener.status.mock.calls).toEqual([['offline']])
	})

	it('asks again for a listener that comes after the last one left', () => {
		const server = fakeServer()
		const listener = fakeListener()

		subscribe(listener)()

		const leave = subscribe(listener)

		leave()

		expect(server.streams).toHaveLength(2)
	})

	it('hands a change to every listener, and nothing that is not one', async () => {
		const server = fakeServer()
		const first = fakeListener()
		const second = fakeListener()
		const leaveFirst = subscribe(first)
		const leaveSecond = subscribe(second)

		server.streams[0]?.open()
		await settle()
		server.streams[0]?.send(': ping\n\nevent: change\ndata: {"topics": ["downloads"], "ver')
		server.streams[0]?.send('sion": 7}\n\nevent: change\ndata: not the contract\n\n')
		server.streams[0]?.send('event: other\ndata: {"topics": ["downloads"]}\n\n')
		await settle()
		leaveFirst()
		leaveSecond()

		expect(first.change.mock.calls).toEqual([[['downloads'], 7]])
		expect(second.change.mock.calls).toEqual([[['downloads'], 7]])
		expect(first.reopen).not.toHaveBeenCalled()
	})

	it('tells a listener the state of the stream as it joins and as it changes', async () => {
		jest.useFakeTimers()

		const server = fakeServer()
		const listener = fakeListener()
		const leave = subscribe(listener)

		server.streams[0]?.open()
		await settle()
		server.streams[0]?.fail()
		await settle()
		leave()

		expect(listener.status.mock.calls).toEqual([['connecting'], ['open'], ['offline']])
	})

	it('asks for no stream before the page has loaded, and then for one', () => {
		const server = fakeServer()

		setReadyState('interactive')

		const leaveFirst = subscribe(fakeListener())
		const leaveSecond = subscribe(fakeListener())
		const early = server.streams.length

		setReadyState('complete')
		dispatchEvent(new Event('load'))
		dispatchEvent(new Event('load'))
		leaveFirst()
		leaveSecond()

		expect(early).toBe(0)
		expect(server.streams).toHaveLength(1)
	})

	it('waits for the page no longer once the last listener left', () => {
		const server = fakeServer()
		const waiting = spyOn(globalThis, 'removeEventListener')

		setReadyState('interactive')
		subscribe(fakeListener())()
		setReadyState('complete')
		dispatchEvent(new Event('load'))

		expect(waiting.mock.calls.map(([name]) => name)).toEqual(['load'])
		expect(server.streams).toHaveLength(0)
	})
})
