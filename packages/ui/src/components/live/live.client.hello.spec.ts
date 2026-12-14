import { afterEach, describe, expect, it, jest, mock, spyOn } from 'bun:test'

import { httpDate, retryAfterOf } from './live.backoff'
import { subscribe } from './live.client'
import { fakeListener, fakeServer, settle } from './live.testing'

describe('live stream opening', () => {
	afterEach(() => {
		document.head.replaceChildren()
		jest.useRealTimers()
		mock.restore()
	})

	it('fetches every region once when the stream opens ahead of the page', async () => {
		const server = fakeServer()

		document.head.innerHTML = '<meta name="oc-live-version" content="7">'

		const first = fakeListener()
		const second = fakeListener()
		const leaveFirst = subscribe(first)
		const leaveSecond = subscribe(second)

		server.streams[0]?.open()
		server.streams[0]?.hello(8)
		await settle()
		leaveFirst()
		leaveSecond()

		expect(first.reopen).toHaveBeenCalledTimes(1)
		expect(second.reopen).toHaveBeenCalledTimes(1)
	})

	it.each([
		['at the page’s version', '<meta name="oc-live-version" content="7">', 7],
		['behind it', '<meta name="oc-live-version" content="7">', 6],
		['on a page that says no version', '', 8],
		['on a page whose version does not read', '<meta name="oc-live-version" content="v7">', 8],
	])('fetches nothing when the stream opens %s', async (_what, meta, version) => {
		const server = fakeServer()

		document.head.innerHTML = meta

		const listener = fakeListener()
		const leave = subscribe(listener)

		server.streams[0]?.open()
		server.streams[0]?.hello(version)
		await settle()
		leave()

		expect(listener.reopen).not.toHaveBeenCalled()
	})

	it('checks only the document’s first hello, and once after a break', async () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const server = fakeServer()

		document.head.innerHTML = '<meta name="oc-live-version" content="7">'

		const listener = fakeListener()
		const leave = subscribe(listener)

		// The first attempt breaks before it says anything
		server.streams[0]?.refuse(502)
		await settle()
		jest.advanceTimersByTime(1000)
		server.streams[1]?.open()
		server.streams[1]?.hello(9)
		await settle()
		server.streams[1]?.end()
		await settle()
		jest.advanceTimersByTime(1000)
		server.streams[2]?.open()
		server.streams[2]?.hello(12)
		await settle()
		leave()

		// One for each break, none for the hellos
		expect(server.streams).toHaveLength(3)
		expect(listener.reopen).toHaveBeenCalledTimes(2)
	})

	it('waits as long as a busy server asks before it asks again', async () => {
		jest.useFakeTimers()
		spyOn(Math, 'random').mockReturnValue(1)

		const server = fakeServer()
		const leave = subscribe(fakeListener())

		server.streams[0]?.refuse(429, { 'Retry-After': '10' })
		await settle()
		jest.advanceTimersByTime(9999)

		const early = server.streams.length

		jest.advanceTimersByTime(1)

		const after = server.streams.length

		server.streams[1]?.refuse(503, { 'Retry-After': '86400' })
		await settle()
		jest.advanceTimersByTime(59_999)

		const held = server.streams.length

		jest.advanceTimersByTime(1)
		leave()

		expect(early).toBe(1)
		expect(after).toBe(2)
		expect(held).toBe(2)
		expect(server.streams).toHaveLength(3)
	})

	it('reads Retry-After as seconds or a date, between a second and a minute, at 429 and 503 only', () => {
		const now = Date.parse('2026-12-14T12:00:00Z')

		function answer(status: number, value: string): number | undefined {
			return retryAfterOf(new Response('', { status, headers: { 'Retry-After': value } }), now)
		}

		expect(answer(429, '5')).toBe(5000)
		expect(answer(503, '0')).toBe(1000)
		expect(answer(503, '3600')).toBe(60_000)
		expect(answer(503, 'Mon, 14 Dec 2026 12:00:20 GMT')).toBe(20_000)
		expect(answer(503, 'Monday, 14-Dec-26 12:00:30 GMT')).toBe(30_000)
		expect(answer(503, 'Mon Dec 14 12:00:40 2026')).toBe(40_000)
		expect(answer(503, 'Mon Dec 14 12:10:00 2026')).toBe(60_000)
		expect(answer(503, 'Sun, 13 Dec 2026 12:00:00 GMT')).toBe(1000)
		expect(answer(503, 'Mon, 31 Feb 2026 12:00:00 GMT')).toBeUndefined()
		expect(answer(503, 'Mon, 14 Dec 2026 12:00:20 PST')).toBeUndefined()
		expect(answer(503, '2026-12-14T12:00:20Z')).toBeUndefined()
		expect(answer(503, 'soon')).toBeUndefined()
		expect(answer(503, '-5')).toBeUndefined()
		expect(answer(502, '5')).toBeUndefined()
		expect(retryAfterOf(new Response('', { status: 429 }), now)).toBeUndefined()
		// Two digits are this century's, unless that is more than 50 years ahead
		expect(httpDate('Sunday, 06-Nov-94 08:49:37 GMT', now)).toBe(Date.parse('1994-11-06T08:49:37Z'))
		expect(httpDate('Sun Nov  6 08:49:37 1994', now)).toBe(Date.parse('1994-11-06T08:49:37Z'))
		expect(httpDate('Mon, 14 Dec 2026 24:00:00 GMT', now)).toBeUndefined()
	})

	it('reads a two-digit year against the moment 50 years ahead, and any four-digit year as it is', () => {
		const newYear = Date.parse('2026-01-01T00:00:00Z')

		// 31 Dec 2076 is past 1 Jan 2076: more than 50 years ahead, so it is 1976
		expect(httpDate('Thursday, 31-Dec-76 23:59:59 GMT', newYear)).toBe(
			Date.parse('1976-12-31T23:59:59Z'),
		)
		// The moment 50 years ahead is not more than that
		expect(httpDate('Wednesday, 01-Jan-76 00:00:00 GMT', newYear)).toBe(
			Date.parse('2076-01-01T00:00:00Z'),
		)
		expect(httpDate('Friday, 01-Jan-27 00:00:00 GMT', newYear)).toBe(
			Date.parse('2027-01-01T00:00:00Z'),
		)
		expect(httpDate('Mon, 01 Jan 0005 00:00:00 GMT', newYear)).toBe(
			Date.parse('0005-01-01T00:00:00Z'),
		)
		expect(httpDate('Mon Jan  1 00:00:00 0099', newYear)).toBe(Date.parse('0099-01-01T00:00:00Z'))
		// 2100 is the year a 29th of February written in 2126 names, and it has none
		expect(httpDate('Tuesday, 29-Feb-00 00:00:00 GMT', Date.parse('2126-01-01T00:00:00Z'))).toBe(
			undefined,
		)
		expect(httpDate('Tuesday, 29-Feb-00 00:00:00 GMT', newYear)).toBe(
			Date.parse('2000-02-29T00:00:00Z'),
		)
	})

	it('reads a leap second as the second after it, and no other 60th second', () => {
		const now = Date.parse('2016-12-31T23:59:00Z')

		expect(httpDate('Sat, 31 Dec 2016 23:59:60 GMT', now)).toBe(Date.parse('2017-01-01T00:00:00Z'))
		expect(httpDate('Saturday, 31-Dec-16 23:59:60 GMT', now)).toBe(
			Date.parse('2017-01-01T00:00:00Z'),
		)
		expect(httpDate('Sat, 31 Dec 2016 23:58:60 GMT', now)).toBeUndefined()
		expect(httpDate('Sat, 31 Dec 2016 23:59:61 GMT', now)).toBeUndefined()
	})
})
