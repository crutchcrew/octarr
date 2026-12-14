/** Sign-in attempts allowed for one username from one address before it has to wait. A success starts the count again. */
export const MAX_FAILURES = 5

/** The failures are counted over this long, and the wait lasts until the oldest one leaves it. */
export const WINDOW_SECONDS = 15 * 60

/** A cap on what is remembered, so a flood of made-up usernames can't grow the map without bound. */
const MAX_KEYS = 10_000

export interface AttemptLimiter {
	/** Seconds until another attempt is allowed, or 0 when one is allowed now. */
	retryAfter: (username: string, address: string) => number
	/** Counts an attempt. Called before the password check, so attempts sent together all count. */
	recordAttempt: (username: string, address: string) => void
	/** Forgets the attempts, the successful one included. */
	recordSuccess: (username: string, address: string) => void
}

function keyOf(username: string, address: string): string {
	return `${username.toLowerCase()}\n${address}`
}

/**
 * Slows password guessing. The count is per username and client address, kept in memory: it resets
 * on restart, which is fine for a limit whose job is to make guessing slow, not to keep a record.
 */
export function createAttemptLimiter(clock = (): number => Date.now() / 1000): AttemptLimiter {
	const attempts = new Map<string, number[]>()

	function recent(key: string): number[] {
		const since = clock() - WINDOW_SECONDS
		const times = (attempts.get(key) ?? []).filter((time) => time > since)

		if (times.length === 0) {
			attempts.delete(key)
		} else {
			attempts.set(key, times)
		}

		return times
	}

	return {
		retryAfter(username, address) {
			const times = recent(keyOf(username, address))

			// The oldest attempt in the window is the one whose leaving frees the next
			return times.length >= MAX_FAILURES ? Math.ceil(times[0] + WINDOW_SECONDS - clock()) : 0
		},
		recordAttempt(username, address) {
			const key = keyOf(username, address)

			// A map keeps insertion order, so its first key is the one remembered longest
			if (!attempts.has(key) && attempts.size >= MAX_KEYS) {
				attempts.delete(attempts.keys().next().value ?? key)
			}

			attempts.set(key, [...recent(key), clock()])
		},
		recordSuccess(username, address) {
			attempts.delete(keyOf(username, address))
		},
	}
}
