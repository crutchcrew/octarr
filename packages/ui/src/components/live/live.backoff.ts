const FIRST_WAIT = 1000

const LONGEST_WAIT = 30_000

/**
 * How long to wait before the next attempt: a second, doubling with every failure up to half a
 * minute, and a random half of that taken off. Without the randomness every open page would come
 * back at the same instant after the server restarts.
 */
export function backoff(failures: number): number {
	const ceiling = Math.min(LONGEST_WAIT, FIRST_WAIT * 2 ** failures)

	return ceiling / 2 + (Math.random() * ceiling) / 2
}

/* The shortest and the longest wait a server's `Retry-After` is held to. */
const RETRY_AFTER_LEAST = 1000

const RETRY_AFTER_MOST = 60_000

const MONTHS = ['jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec']

/* The three forms of an HTTP date a recipient reads (RFC 9110, section 5.6.7), always in GMT. */
const HTTP_DATES = [
	// IMF-fixdate: `Sun, 06 Nov 1994 08:49:37 GMT`
	/^(?:mon|tue|wed|thu|fri|sat|sun), (?<day>\d{2}) (?<month>[a-z]{3}) (?<year>\d{4}) (?<time>\d{2}:\d{2}:\d{2}) gmt$/iu,
	// RFC 850: `Sunday, 06-Nov-94 08:49:37 GMT`
	/^(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday), (?<day>\d{2})-(?<month>[a-z]{3})-(?<year>\d{2}) (?<time>\d{2}:\d{2}:\d{2}) gmt$/iu,
	// Asctime: `Sun Nov  6 08:49:37 1994`
	/^(?:mon|tue|wed|thu|fri|sat|sun) (?<month>[a-z]{3}) (?<day>[ \d]\d) (?<time>\d{2}:\d{2}:\d{2}) (?<year>\d{4})$/iu,
]

/* The parts of a date as an HTTP date writes them, the year aside. */
interface DateParts {
	month: number
	day: number
	hours: number
	minutes: number
	seconds: number
}

/*
 * The moment `parts` name in `year`, any year at all, as `Date.UTC` would map years below 100 to
 * the 1900s. Undefined for a day the month doesn't have. A leap second (`23:59:60`) is read as the
 * second after it, which is when a wait for it ends.
 */
function moment(
	year: number,
	{ month, day, hours, minutes, seconds }: DateParts,
): number | undefined {
	const date = new Date(0)
	const leap = seconds === 60

	date.setUTCFullYear(year, month, day)
	date.setUTCHours(hours, minutes, leap ? 59 : seconds)

	if (date.getUTCFullYear() !== year || date.getUTCMonth() !== month || date.getUTCDate() !== day) {
		return undefined
	}

	return date.getTime() + (leap ? 1000 : 0)
}

/* Whether one date, written as its fields from the year down, comes before another or with it. */
function notAfter(date: readonly number[], other: readonly number[]): boolean {
	const differs = date.findIndex((field, index) => field !== other[index])

	return differs === -1 || (date[differs] ?? 0) < (other[differs] ?? 0)
}

/*
 * An RFC 850 date's two-digit year: the latest year with those digits that is not more than 50
 * years ahead of `now`, the date as written against that moment (RFC 9110, section 5.6.7). The
 * year is chosen first and the date checked in it after, so a day that year lacks, such as the
 * 29th of February, is no date rather than one a century off.
 */
function twoDigitYear(digits: number, parts: DateParts, now: number): number | undefined {
	const cutoff = new Date(now)

	cutoff.setUTCFullYear(cutoff.getUTCFullYear() + 50)

	const limit = [
		cutoff.getUTCFullYear(),
		cutoff.getUTCMonth(),
		cutoff.getUTCDate(),
		cutoff.getUTCHours(),
		cutoff.getUTCMinutes(),
		cutoff.getUTCSeconds(),
	]

	const { month, day, hours, minutes, seconds } = parts
	const century = Math.floor(new Date(now).getUTCFullYear() / 100) * 100

	const year = [century + 100, century, century - 100]
		.map((start) => start + digits)
		.find((candidate) => notAfter([candidate, month, day, hours, minutes, seconds], limit))

	return year === undefined ? undefined : moment(year, parts)
}

/*
 * An HTTP date in milliseconds, in any of its three forms. Undefined for anything else, a date
 * `Date.parse` would read in some other form included.
 */
export function httpDate(value: string, now: number): number | undefined {
	const found = HTTP_DATES.map((form) => form.exec(value)?.groups).find(Boolean)

	if (found === undefined) {
		return undefined
	}

	// Every form writes the time as three pairs of digits
	const [hours = 0, minutes = 0, seconds = 0] = found.time.split(':').map(Number)

	const parts: DateParts = {
		month: MONTHS.indexOf(found.month.toLowerCase()),
		day: Number(found.day),
		hours,
		minutes,
		seconds,
	}

	// A minute has a 61st second only as the last of a day, when a leap second is added
	const leap = seconds === 60 && hours === 23 && minutes === 59

	if (parts.month === -1 || hours > 23 || minutes > 59 || (seconds > 59 && !leap)) {
		return undefined
	}

	return found.year.length === 2
		? twoDigitYear(Number(found.year), parts, now)
		: moment(Number(found.year), parts)
}

/*
 * How long a refusal asks to be left alone, in milliseconds: `Retry-After` as seconds or as a
 * date, held between the least and the most. Undefined without one that reads.
 */
export function retryAfterOf(response: Response, now = Date.now()): number | undefined {
	if (response.status !== 429 && response.status !== 503) {
		return undefined
	}

	const value = response.headers.get('Retry-After')?.trim() ?? ''

	let wait: number | undefined

	if (/^\d+$/u.test(value)) {
		wait = Number(value) * 1000
	} else {
		const date = httpDate(value, now)

		wait = date === undefined ? undefined : date - now
	}

	return wait === undefined
		? undefined
		: Math.min(RETRY_AFTER_MOST, Math.max(RETRY_AFTER_LEAST, wait))
}
