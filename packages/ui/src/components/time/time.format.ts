/** How a time reads: how long ago it was, the date and time itself, or the time that has passed since. */
export type TimeFormat = 'relative' | 'absolute' | 'duration'

/** What a time reads as at one moment. */
export interface TimeView {
	text: string
	/* The moment the text stops being true, as epoch milliseconds. Undefined when it never changes. */
	due: number | undefined
}

/** What stands where a time cannot be read and there is nothing else to show for it. */
export const UNKNOWN_TIME = 'Unknown time'

/** The moment as epoch milliseconds, or undefined for a value that is missing or no date. */
export function toTime(value: Date | string | number | null | undefined): number | undefined {
	if (value === null || value === undefined || value === '') {
		return undefined
	}

	const time = new Date(value).getTime()

	return Number.isNaN(time) ? undefined : time
}

const SECOND = 1000

const MINUTE = 60 * SECOND

const HOUR = 60 * MINUTE

const DAY = 24 * HOUR

/* Below this a time reads as "now": a count of single seconds is noise. */
const NOW = 10 * SECOND

const formats = new Map<string, Intl.DateTimeFormat>()

const relatives = new Map<string, Intl.RelativeTimeFormat>()

const units = new Map<string, Intl.NumberFormat>()

/* A formatter is costly to build and a page shows many times, so each is built once. */
function cached<Format>(cache: Map<string, Format>, key: string, build: () => Format): Format {
	const known = cache.get(key)

	if (known !== undefined) {
		return known
	}

	const built = build()

	cache.set(key, built)

	return built
}

/**
 * The date and time in words, like "Dec 14, 2026, 10:00 AM UTC". With a time zone it names the
 * zone, which is what the server writes: it does not know the reader's. Without one it is in the
 * reader's own zone and leaves the name out.
 */
export function formatAbsolute(time: number | Date, locale?: string, timeZone?: string): string {
	const format = cached(formats, `${locale}|${timeZone}`, () =>
		timeZone === undefined
			? new Intl.DateTimeFormat(locale, { dateStyle: 'medium', timeStyle: 'short' })
			: new Intl.DateTimeFormat(locale, {
					year: 'numeric',
					month: 'short',
					day: 'numeric',
					hour: 'numeric',
					minute: '2-digit',
					timeZoneName: 'short',
					timeZone,
				}),
	)

	return format.format(time)
}

/** The date and time in full, with the weekday, the seconds and the reader's time zone. */
export function formatFull(time: number | Date, locale?: string): string {
	const format = cached(
		formats,
		`${locale}|full`,
		() => new Intl.DateTimeFormat(locale, { dateStyle: 'full', timeStyle: 'long' }),
	)

	return format.format(time)
}

function startOfDay(time: number): number {
	return new Date(time).setHours(0, 0, 0, 0)
}

/* Rounded, because a day with a clock change is an hour short or long. */
function calendarDays(from: number, to: number): number {
	return Math.round((startOfDay(to) - startOfDay(from)) / DAY)
}

function nextMidnight(time: number): number {
	return new Date(time).setHours(24, 0, 0, 0)
}

/*
 * When a count of whole `step`s changes. A past time gains a step the moment the next one is full.
 * A time to come loses one a millisecond after it stops being full.
 */
function nextStep(then: number, now: number, step: number): number {
	const count = Math.floor(Math.abs(now - then) / step)

	return now >= then ? then + (count + 1) * step : then - count * step + 1
}

/* A week from seven days, a month from thirty, a year from 365: whole ones, counted in days. */
function formatDays(format: Intl.RelativeTimeFormat, days: number, sign: number): string {
	if (days < 7) {
		return format.format(sign * days, 'day')
	}

	if (days < 30) {
		return format.format(sign * Math.floor(days / 7), 'week')
	}

	return days < 365
		? format.format(sign * Math.floor(days / 30), 'month')
		: format.format(sign * Math.floor(days / 365), 'year')
}

/**
 * How long ago `then` was, or how far off it is: "now", "3 minutes ago", "in 2 hours", "yesterday".
 * Up to a day it counts whole seconds, minutes and hours. From a day on it counts calendar days in
 * the reader's time zone, so "yesterday" is the day before today and not just 24 hours back.
 */
export function describeRelative(then: number, now: number, locale?: string): TimeView {
	const format = cached(
		relatives,
		`${locale}`,
		() => new Intl.RelativeTimeFormat(locale, { numeric: 'auto' }),
	)

	const size = Math.abs(now - then)
	const sign = now >= then ? -1 : 1

	if (size < NOW) {
		return { text: format.format(0, 'second'), due: then + NOW }
	}

	if (size < MINUTE) {
		return {
			text: format.format(sign * Math.floor(size / SECOND), 'second'),
			due: nextStep(then, now, SECOND),
		}
	}

	if (size < HOUR) {
		return {
			text: format.format(sign * Math.floor(size / MINUTE), 'minute'),
			due: nextStep(then, now, MINUTE),
		}
	}

	if (size < DAY) {
		return {
			text: format.format(sign * Math.floor(size / HOUR), 'hour'),
			due: nextStep(then, now, HOUR),
		}
	}

	// A time to come starts counting hours once it is less than a day off, which no midnight marks
	const lastDay = sign === 1 ? then - DAY + 1 : Infinity

	return {
		text: formatDays(format, Math.abs(calendarDays(then, now)), sign),
		due: Math.min(nextMidnight(now), lastDay),
	}
}

function amount(
	value: number,
	name: 'day' | 'hour' | 'minute' | 'second',
	locale: string | undefined,
): string {
	const format = cached(
		units,
		`${locale}|${name}`,
		() => new Intl.NumberFormat(locale, { style: 'unit', unit: name, unitDisplay: 'narrow' }),
	)

	return format.format(value)
}

/**
 * The time between `then` and `now` in its two largest units: "42s", "12m 5s", "3h 12m", "4d 3h".
 * It does not say which of the two came first.
 */
export function describeDuration(then: number, now: number, locale?: string): TimeView {
	const size = Math.abs(now - then)

	if (size < MINUTE) {
		const text = amount(Math.floor(size / SECOND), 'second', locale)

		return { text, due: nextStep(then, now, SECOND) }
	}

	if (size < HOUR) {
		const minutes = amount(Math.floor(size / MINUTE), 'minute', locale)
		const seconds = amount(Math.floor((size % MINUTE) / SECOND), 'second', locale)

		return { text: `${minutes} ${seconds}`, due: nextStep(then, now, SECOND) }
	}

	if (size < DAY) {
		const hours = amount(Math.floor(size / HOUR), 'hour', locale)
		const minutes = amount(Math.floor((size % HOUR) / MINUTE), 'minute', locale)

		return { text: `${hours} ${minutes}`, due: nextStep(then, now, MINUTE) }
	}

	const days = amount(Math.floor(size / DAY), 'day', locale)
	const hours = amount(Math.floor((size % DAY) / HOUR), 'hour', locale)

	return { text: `${days} ${hours}`, due: nextStep(then, now, HOUR) }
}

/** What `then` reads as at `now` in each format, and when that stops being true. */
export const describers: Record<
	TimeFormat,
	(then: number, now: number, locale?: string) => TimeView
> = {
	relative: describeRelative,
	absolute: (then, _now, locale) => ({ text: formatAbsolute(then, locale), due: undefined }),
	duration: describeDuration,
}
