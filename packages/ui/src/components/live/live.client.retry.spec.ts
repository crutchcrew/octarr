import { afterEach, describe, expect, it, jest, mock, spyOn } from 'bun:test'

import { subscribe } from './live.client'
import { fakeListener, fakeServer, settle, type FakeStream } from './live.testing'

describe('live stream breaks', () => {
	afterEach(() => {
		jest.useRealTimers()
		mock.restore()
	})

	it('asks anew after a break, and says so once the stream is back', async () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const server = fakeServer()
		const listener = fakeListener()
		const leave = subscribe(listener)

		server.streams[0]?.open()
		await settle()
		server.streams[0]?.fail()
		await settle()
		jest.advanceTimersByTime(999)

		const early = server.streams.length

		jest.advanceTimersByTime(1)

		const before = listener.reopen.mock.calls.length

		server.streams[1]?.open()
		await settle()
		leave()

		expect(early).toBe(1)
		expect(server.streams).toHaveLength(2)
		expect(before).toBe(0)
		expect(listener.reopen).toHaveBeenCalledTimes(1)
	})

	it.each([
		[
			'the stream ends',
			(stream: FakeStream) => {
				stream.open()
				stream.end()
			},
		],
		[
			'the answer is no stream',
			(stream: FakeStream) => {
				stream.open('text/html')
			},
		],
		[
			'the server fails',
			(stream: FakeStream) => {
				stream.refuse(503)
			},
		],
		[
			'the request fails, as it does at a redirect',
			(stream: FakeStream) => {
				stream.fail()
			},
		],
	])('takes it for a break when %s', async (_what, answer) => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const server = fakeServer()
		const listener = fakeListener()
		const leave = subscribe(listener)

		for (const stream of server.streams) {
			answer(stream)
		}

		await settle()
		jest.advanceTimersByTime(1000)
		leave()

		expect(listener.status.mock.calls.at(-1)).toEqual(['offline'])
		expect(server.streams).toHaveLength(2)
	})

	it.each([401, 403])('gives the stream up for good at a %d', async (status) => {
		jest.useFakeTimers()

		const server = fakeServer()
		const listener = fakeListener()
		const late = fakeListener()
		const leave = subscribe(listener)

		server.streams[0]?.refuse(status)
		await settle()
		jest.advanceTimersByTime(120_000)

		const leaveLate = subscribe(late)

		leave()
		leaveLate()

		expect(listener.status.mock.calls).toEqual([['connecting'], ['ended']])
		expect(late.status.mock.calls).toEqual([['ended']])
		expect(listener.reopen).not.toHaveBeenCalled()
		expect(server.streams).toHaveLength(1)
	})

	it('waits longer after every failure in a row, and starts over once a stream said something', async () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const server = fakeServer()
		const leave = subscribe(fakeListener())

		server.streams[0]?.fail()
		await settle()
		jest.advanceTimersByTime(1000)
		server.streams[1]?.open()
		await settle()
		server.streams[1]?.end()
		await settle()
		jest.advanceTimersByTime(1999)

		const early = server.streams.length

		jest.advanceTimersByTime(1)
		server.streams[2]?.open()
		await settle()
		server.streams[2]?.send(': ping\n\n')
		await settle()
		server.streams[2]?.fail()
		await settle()
		jest.advanceTimersByTime(1000)
		leave()

		expect(early).toBe(2)
		expect(server.streams).toHaveLength(4)
	})

	it('leaves the wait after a break to run out, whoever joins meanwhile', async () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const server = fakeServer()
		const leaveFirst = subscribe(fakeListener())

		server.streams[0]?.fail()
		await settle()
		jest.advanceTimersByTime(500)

		const leaveSecond = subscribe(fakeListener())
		const duringTheWait = server.streams.length

		jest.advanceTimersByTime(500)

		const afterTheWait = server.streams.length

		jest.advanceTimersByTime(60_000)
		leaveFirst()
		leaveSecond()

		expect(duringTheWait).toBe(1)
		expect(afterTheWait).toBe(2)
		expect(server.streams).toHaveLength(2)
	})

	it('makes no new attempt once the last listener left during the wait', async () => {
		jest.useFakeTimers()

		const server = fakeServer()
		const leave = subscribe(fakeListener())

		server.streams[0]?.fail()
		await settle()
		leave()
		jest.advanceTimersByTime(60_000)

		expect(server.streams).toHaveLength(1)
	})

	it.each([
		['a 204', 'text/event-stream', 204],
		['a 206', 'text/event-stream', 206],
		['a type that only begins like the stream’s', 'text/event-stream-plus', 200],
		['a type that names the stream in a parameter', 'application/json; for=text/event-stream', 200],
	])('takes %s for no stream', async (_what, type, status) => {
		jest.useFakeTimers()

		const server = fakeServer()
		const listener = fakeListener()
		const leave = subscribe(listener)

		server.streams[0]?.open(type, status)
		await settle()
		leave()

		expect(listener.status.mock.calls.at(-1)).toEqual(['offline'])
	})

	it('reads a stream whose type is written in another case, with parameters', async () => {
		const server = fakeServer()
		const listener = fakeListener()
		const leave = subscribe(listener)

		server.streams[0]?.open(' Text/Event-Stream ; charset=utf-8')
		await settle()
		leave()

		expect(listener.status.mock.calls.at(-1)).toEqual(['open'])
	})

	it.each([
		[
			'the answer is refused',
			(stream: FakeStream) => {
				stream.refuse(503)
			},
		],
		[
			'the answer is no stream',
			(stream: FakeStream) => {
				stream.open('text/html')
			},
		],
	])('ends the request when %s, so its body is not left open', async (_what, answer) => {
		jest.useFakeTimers()

		const server = fakeServer()
		const leave = subscribe(fakeListener())

		for (const stream of server.streams) {
			answer(stream)
		}

		await settle()

		const closed = server.streams[0]?.closed

		leave()

		expect(closed).toBe(true)
	})

	it('lets go of the stream it was reading when the reading fails', async () => {
		jest.useFakeTimers()

		const server = fakeServer()
		const leave = subscribe(fakeListener())

		server.streams[0]?.open()
		await settle()
		server.streams[0]?.fail()
		await settle()

		const [stream] = server.streams

		leave()

		expect(stream.closed).toBe(true)
		expect(stream.body?.locked).toBe(false)
	})

	it('ends the request and tries again when a listener throws', async () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const server = fakeServer()
		const listener = fakeListener()

		listener.change.mockImplementation(() => {
			throw new Error('A region broke')
		})

		const leave = subscribe(listener)

		server.streams[0]?.open()
		await settle()
		server.streams[0]?.change('downloads')
		await settle()

		const [stream] = server.streams
		const after = [stream.closed, stream.body?.locked, listener.status.mock.calls.at(-1)]

		jest.advanceTimersByTime(1000)
		leave()

		expect(after).toEqual([true, false, ['offline']])
		expect(server.streams).toHaveLength(2)
	})
})
