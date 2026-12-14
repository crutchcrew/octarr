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
	} else if (/^[a-z]{3},/iu.test(value)) {
		// An HTTP date always opens with the day's name: anything else that `Date` would read,
		// such as a negative number, is not one
		const date = Date.parse(value)

		wait = Number.isNaN(date) ? undefined : date - now
	}

	return wait === undefined
		? undefined
		: Math.min(RETRY_AFTER_MOST, Math.max(RETRY_AFTER_LEAST, wait))
}
