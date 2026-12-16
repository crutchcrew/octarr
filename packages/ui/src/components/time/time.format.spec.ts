import { describe, expect, it } from 'bun:test'

import {
	describeDuration,
	describeRelative,
	describers,
	formatAbsolute,
	toTime,
} from './time.format'

const SECOND = 1000

const MINUTE = 60 * SECOND

const HOUR = 60 * MINUTE

const DAY = 24 * HOUR

/* A Monday noon. The specs run in UTC, so the calendar days are UTC's. */
const NOW = Date.parse('2026-12-14T12:00:00Z')

describe('time format', () => {
	it.each([
		[0, 'now'],
		[10 * SECOND - 1, 'now'],
		[10 * SECOND, '10 seconds ago'],
		[MINUTE - 1, '59 seconds ago'],
		[MINUTE, '1 minute ago'],
		[HOUR - 1, '59 minutes ago'],
		[HOUR, '1 hour ago'],
		[DAY - 1, '23 hours ago'],
		[DAY, 'yesterday'],
		[6 * DAY, '6 days ago'],
		[7 * DAY, 'last week'],
		[29 * DAY, '4 weeks ago'],
		[30 * DAY, 'last month'],
		[364 * DAY, '12 months ago'],
		[365 * DAY, 'last year'],
		[800 * DAY, '2 years ago'],
	])('reads a time %d ms back as "%s"', (age, text) => {
		const view = describeRelative(NOW - age, NOW, 'en')

		expect(view.text).toBe(text)
	})

	it.each([
		[10 * SECOND - 1, 'now'],
		[10 * SECOND, 'in 10 seconds'],
		[MINUTE, 'in 1 minute'],
		[2 * HOUR - 1, 'in 1 hour'],
		[2 * HOUR, 'in 2 hours'],
		[DAY - 1, 'in 23 hours'],
		[DAY, 'tomorrow'],
		[9 * DAY, 'next week'],
	])('reads a time %d ms ahead as "%s"', (wait, text) => {
		const view = describeRelative(NOW + wait, NOW, 'en')

		expect(view.text).toBe(text)
	})

	it('counts calendar days, not spans of 24 hours', () => {
		const wednesday = Date.parse('2026-12-16T00:30:00Z')
		const monday = Date.parse('2026-12-14T23:40:00Z')

		const view = describeRelative(monday, wednesday, 'en')

		expect(view.text).toBe('2 days ago')
	})

	it('speaks the language it is given', () => {
		const view = describeRelative(NOW - 3 * MINUTE, NOW, 'de')

		expect(view.text).toBe('vor 3 Minuten')
	})

	it.each([
		['until it stops reading "now"', 4 * SECOND, 10 * SECOND],
		['at the next whole second', 12 * SECOND + 500, 13 * SECOND],
		['at the next whole minute', 3 * MINUTE + 30 * SECOND, 4 * MINUTE],
		['at the next whole hour', 5 * HOUR + 1, 6 * HOUR],
	])('is due %s', (_when, age, due) => {
		const then = NOW - age

		const view = describeRelative(then, NOW, 'en')

		expect(view.due).toBe(then + due)
	})

	it('is due at the next midnight once it counts days', () => {
		const view = describeRelative(NOW - 3 * DAY, NOW, 'en')

		expect(view.due).toBe(Date.parse('2026-12-15T00:00:00Z'))
	})

	it('is due a millisecond after a time to come loses a whole unit', () => {
		const then = NOW + 2 * HOUR + 30 * MINUTE

		const view = describeRelative(then, NOW, 'en')

		expect(view.text).toBe('in 2 hours')
		expect(view.due).toBe(then - 2 * HOUR + 1)
		expect(describeRelative(then, then - 2 * HOUR + 1, 'en').text).toBe('in 1 hour')
	})

	it('is due when a time to come is less than a day off, before any midnight', () => {
		const then = NOW + DAY + HOUR

		const view = describeRelative(then, NOW, 'en')

		expect(view.text).toBe('tomorrow')
		expect(view.due).toBe(then - DAY + 1)
	})

	it.each([
		[0, '0s'],
		[MINUTE - 1, '59s'],
		[MINUTE, '1m 0s'],
		[HOUR - 1, '59m 59s'],
		[HOUR, '1h 0m'],
		[DAY - 1, '23h 59m'],
		[DAY, '1d 0h'],
		[4 * DAY + 3 * HOUR + 59 * MINUTE, '4d 3h'],
	])('reads %d ms passed as "%s"', (age, text) => {
		const view = describeDuration(NOW - age, NOW, 'en')

		expect(view.text).toBe(text)
	})

	it.each([
		['every second under an hour', 12 * MINUTE + 5 * SECOND + 400, 12 * MINUTE + 6 * SECOND],
		['every minute under a day', 3 * HOUR + 12 * MINUTE + 1, 3 * HOUR + 13 * MINUTE],
		['every hour from a day on', 4 * DAY + 3 * HOUR + 1, 4 * DAY + 4 * HOUR],
	])('a duration is due %s', (_when, age, due) => {
		const then = NOW - age

		const view = describeDuration(then, NOW, 'en')

		expect(view.due).toBe(then + due)
	})

	// The exact wording of a date is the ICU data's, which differs between platforms: only its parts are checked
	it('writes the date and time with the zone the server names', () => {
		const text = formatAbsolute(Date.parse('2026-12-14T10:00:00Z'), 'en', 'UTC')

		expect(text).toStartWith('Dec 14, 2026')
		expect(text).toContain('10:00')
		expect(text).toEndWith('UTC')
	})

	it('writes the reader’s own date and time without naming a zone', () => {
		const text = formatAbsolute(Date.parse('2026-12-14T10:00:00Z'), 'en')

		expect(text).toStartWith('Dec 14, 2026')
		expect(text).toContain('10:00')
		expect(text).not.toContain('UTC')
	})

	it('never goes out of date as a date and time', () => {
		const view = describers.absolute(NOW - 3 * MINUTE, NOW, 'en')

		expect(view.text).toContain('11:57')
		expect(view.due).toBeUndefined()
	})

	it.each([
		['a date', new Date(NOW)],
		['epoch milliseconds', NOW],
		['an ISO string', '2026-12-14T12:00:00Z'],
	])('reads %s as the moment it is', (_what, value) => {
		const time = toTime(value)

		expect(time).toBe(NOW)
	})

	it.each([
		['nothing', undefined],
		['null, which is no time and not the year 1970', null],
		['an empty string', ''],
		['words', 'when the queue is empty'],
		['a date that is none', new Date('never')],
		['a number past the end of time', 8.64e15 + 1],
	])('reads %s as no time, without throwing', (_what, value) => {
		const time = toTime(value)

		expect(time).toBeUndefined()
	})
})
