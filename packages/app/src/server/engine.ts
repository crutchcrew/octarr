import { CryptoHasher } from 'bun'
import { timingSafeEqual } from 'node:crypto'

/** The header the engine puts its secret in on every request it forwards or makes itself. */
export const ENGINE_HEADER = 'X-Octarr-Engine'

function digest(value: string): Buffer {
	return new CryptoHasher('sha256').update(value).digest()
}

/**
 * Whether a request may be answered: always when the app runs on its own, and behind the engine
 * only when it carries the secret the engine made up for this boot (`OCTARR_ENGINE_SECRET`).
 *
 * The engine is then the only way in. It has checked the body's size, settled the client's address
 * and replaced the forwarding headers, and anything that reached the app's loopback port without
 * it skipped all of that.
 */
export function cameThroughEngine(request: Request, secret?: string): boolean {
	if (secret === undefined) {
		return true
	}

	const sent = request.headers.get(ENGINE_HEADER)

	// Digests have one length whatever was sent, so how long the comparison takes says nothing
	// about the secret, not even its length
	return sent !== null && timingSafeEqual(digest(sent), digest(secret))
}
