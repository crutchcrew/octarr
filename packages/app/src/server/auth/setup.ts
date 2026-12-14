import { CryptoHasher } from 'bun'
import { randomBytes } from 'node:crypto'

/**
 * The code that proves whoever creates the first account can read the server's log (or set its
 * environment). Without it, the first person to reach a fresh install would own it.
 */
export function createSetupCode(configured?: string): string {
	return configured ?? randomBytes(9).toString('base64url')
}

function digest(value: string): Buffer {
	return new CryptoHasher('sha256').update(value).digest()
}

/** Compares in constant time, on hashes so the lengths are equal whatever was typed. */
export function matchesSetupCode(code: string, typed: string): boolean {
	return crypto.timingSafeEqual(digest(code), digest(typed.trim()))
}
