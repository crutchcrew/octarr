import { password } from 'bun'

/** Long enough to resist guessing without composition rules, which push people to worse passwords. */
export const PASSWORD_MIN_LENGTH = 10

/** Hashing cost grows with length, so an absurd password must not reach the hasher. */
export const PASSWORD_MAX_LENGTH = 256

/** What is wrong with a new password, or null when it is acceptable. */
export function passwordProblem(value: string): string | null {
	if (value.length < PASSWORD_MIN_LENGTH) {
		return `Use at least ${PASSWORD_MIN_LENGTH} characters.`
	}

	if (value.length > PASSWORD_MAX_LENGTH) {
		return `Use at most ${PASSWORD_MAX_LENGTH} characters.`
	}

	return null
}

export async function hashPassword(value: string): Promise<string> {
	return password.hash(value, { algorithm: 'argon2id' })
}

/** A hash of a password nobody has, so a sign-in for an unknown user costs the same as a wrong password. */
const decoy = await hashPassword(crypto.randomUUID())

/**
 * Checks a password against a stored hash. With no hash (unknown user, or an account without a
 * password) it still does the work of a check, so the answer's timing doesn't say which it was.
 */
export async function verifyPassword(value: string, hash: string | null): Promise<boolean> {
	if (value.length > PASSWORD_MAX_LENGTH) {
		return false
	}

	const matches = await password.verify(value, hash ?? decoy)

	return hash !== null && matches
}
