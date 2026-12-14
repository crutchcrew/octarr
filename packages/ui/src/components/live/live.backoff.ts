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

/*
 * An HTTP date in milliseconds, in any of its three forms. Undefined for anything else, a date
 * `Date.parse` would read in some other form included.
 */
export function httpDate(value: string, now: number): number | undefined {
	const parts = HTTP_DATES.map((form) => form.exec(value)?.groups).find(Boolean)

	if (parts === undefined) {
		return undefined
	}

	const month = MONTHS.indexOf(parts.month.toLowerCase())
	// Every form writes the time as three pairs of digits
	const [hours = 0, minutes = 0, seconds = 0] = parts.time.split(':').map(Number)

	if (month === -1) {
		return undefined
	}

	let year = Number(parts.year)

	// Two digits are the year in this century, unless that is more than 50 years ahead
	if (year < 100) {
		const century = Math.floor(new Date(now).getUTCFullYear() / 100) * 100

		year += year + century > new Date(now).getUTCFullYear() + 50 ? century - 100 : century
	}

	const day = Number(parts.day)
	const date = Date.UTC(year, month, day, hours, minutes, seconds)
	const read = new Date(date)

	// A day the month doesn't have, or a time the day doesn't, rolls over: it is no date
	return read.getUTCDate() === day &&
		read.getUTCHours() === hours &&
		read.getUTCMinutes() === minutes
		? date
		: undefined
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
