import { afterEach, describe, expect, it, jest, mock, spyOn } from 'bun:test'

import { backoff, parseChange, sameOrigin, subscribe, topicMatches } from './live.client'
import { fakeEventSources, fakeListener } from './live.testing'

function setReadyState(state: DocumentReadyState): void {
	Object.defineProperty(document, 'readyState', { configurable: true, get: () => state })
}

describe('live stream', () => {
	afterEach(() => {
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

	it('knows an address on the page’s origin from one elsewhere', () => {
		const own = sameOrigin('/api/v1/events')
		const other = sameOrigin('https://elsewhere.test/api/v1/events')

		expect(own?.href).toBe('http://octarr.test/api/v1/events')
		expect(other).toBeUndefined()
	})

	it('opens one stream for every listener and closes it after the last one', () => {
		const sources = fakeEventSources()
		const listener = fakeListener()
		const leaveFirst = subscribe('http://octarr.test/shared', listener)
		const leaveSecond = subscribe('http://octarr.test/shared', fakeListener())

		leaveFirst()

		const afterFirst = sources[0]?.closed

		leaveSecond()

		expect(sources).toHaveLength(1)
		expect(sources[0]?.url).toBe('http://octarr.test/shared')
		expect(afterFirst).toBe(false)
		expect(sources[0]?.closed).toBe(true)
	})

	it('opens a stream again for a listener that comes after the last one left', () => {
		const sources = fakeEventSources()
		const listener = fakeListener()

		subscribe('http://octarr.test/again', listener)()

		const leave = subscribe('http://octarr.test/again', listener)

		leave()

		expect(sources).toHaveLength(2)
	})

	it('hands a change to every listener', () => {
		const sources = fakeEventSources()
		const first = fakeListener()
		const second = fakeListener()
		const leaveFirst = subscribe('http://octarr.test/changes', first)
		const leaveSecond = subscribe('http://octarr.test/changes', second)

		sources[0]?.open()
		sources[0]?.send('{"topics": ["downloads"], "version": 7}')
		sources[0]?.send('not the contract')
		leaveFirst()
		leaveSecond()

		expect(first.change.mock.calls).toEqual([[['downloads'], 7]])
		expect(second.change.mock.calls).toEqual([[['downloads'], 7]])
		expect(first.reopen).not.toHaveBeenCalled()
	})

	it('tells a listener the state of the stream as it joins and as it changes', () => {
		const sources = fakeEventSources()
		const listener = fakeListener()
		const leave = subscribe('http://octarr.test/status', listener)

		jest.useFakeTimers()
		sources[0]?.open()
		sources[0]?.fail()
		leave()

		expect(listener.status.mock.calls).toEqual([['connecting'], ['open'], ['offline']])
	})

	it('opens the stream anew after a break, and says so once it is back', () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const sources = fakeEventSources()
		const listener = fakeListener()
		const leave = subscribe('http://octarr.test/break', listener)

		sources[0]?.open()
		sources[0]?.fail()
		jest.advanceTimersByTime(999)

		const early = sources.length

		jest.advanceTimersByTime(1)

		const before = listener.reopen.mock.calls.length

		sources[1]?.open()
		leave()

		expect(sources[0]?.closed).toBe(true)
		expect(early).toBe(1)
		expect(sources).toHaveLength(2)
		expect(before).toBe(0)
		expect(listener.reopen).toHaveBeenCalledTimes(1)
	})

	it('hears nothing more from a stream it closed', () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const sources = fakeEventSources()
		const listener = fakeListener()
		const leave = subscribe('http://octarr.test/closed', listener)

		sources[0]?.fail()
		sources[0]?.open()
		sources[0]?.change('downloads')
		sources[0]?.fail()
		jest.advanceTimersByTime(1000)

		const early = listener.reopen.mock.calls.length

		sources[1]?.open()
		leave()

		expect(early).toBe(0)
		expect(listener.change).not.toHaveBeenCalled()
		expect(sources).toHaveLength(2)
		expect(listener.reopen).toHaveBeenCalledTimes(1)
	})

	it('waits longer after every failure in a row, and starts over once it is open', () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const sources = fakeEventSources()
		const listener = fakeListener()
		const leave = subscribe('http://octarr.test/backoff', listener)

		sources[0]?.fail()
		jest.advanceTimersByTime(1000)
		sources[1]?.fail()
		jest.advanceTimersByTime(1999)

		const early = sources.length

		jest.advanceTimersByTime(1)
		sources[2]?.open()
		sources[2]?.fail()
		jest.advanceTimersByTime(1000)
		leave()

		expect(early).toBe(2)
		expect(sources).toHaveLength(4)
		expect(listener.reopen).toHaveBeenCalledTimes(1)
	})

	it('makes no new attempt once the last listener left during the wait', () => {
		jest.useFakeTimers()

		const sources = fakeEventSources()

		const leave = subscribe('http://octarr.test/gone', fakeListener())

		sources[0]?.fail()
		leave()
		jest.advanceTimersByTime(60_000)

		expect(sources).toHaveLength(1)
	})

	it('opens no stream before the page has loaded', () => {
		const sources = fakeEventSources()

		setReadyState('interactive')

		const leave = subscribe('http://octarr.test/load', fakeListener())

		const early = sources.length

		setReadyState('complete')
		dispatchEvent(new Event('load'))
		leave()

		expect(early).toBe(0)
		expect(sources).toHaveLength(1)
	})
})
