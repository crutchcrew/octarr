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
