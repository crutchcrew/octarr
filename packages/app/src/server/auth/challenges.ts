import type { Database } from 'bun:sqlite'
import { randomBytes } from 'node:crypto'

/** An authenticator has this long to answer a challenge. */
export const CHALLENGE_TTL_SECONDS = 5 * 60

/**
 * A cap on the sign-in challenges that are remembered. Asking for one needs no account, so a flood
 * of requests must not grow the table without bound: past the cap, the oldest of them go. The
 * challenges for adding a passkey are left alone, so a flood from outside can't push out the one a
 * signed-in user is answering; there is at most one of those per session.
 */
export const MAX_CHALLENGES = 10_000

export type ChallengePurpose = 'registration' | 'authentication'

interface Binding {
	purpose: ChallengePurpose
	/** The session that is adding a passkey. Null for a sign-in, which has no session yet. */
	sessionId: string | null
}

interface ChallengeRow {
	purpose: ChallengePurpose
	challenge: string
	session_id: string | null
	expires_at: number
}

function now(): number {
	return Math.floor(Date.now() / 1000)
}

export function deleteExpiredChallenges(db: Database): number {
	return db.query('DELETE FROM passkey_challenges WHERE expires_at <= ?').run(now()).changes
}

function dropOldestSignInChallenges(db: Database): void {
	const { count } = db
		.query<{ count: number }, []>(
			"SELECT count(*) AS count FROM passkey_challenges WHERE purpose = 'authentication'",
		)
		.get() ?? { count: 0 }

	if (count <= MAX_CHALLENGES) {
		return
	}

	// Oldest first along the expiry index, so only the rows that go are read
	db.query(
		`DELETE FROM passkey_challenges WHERE id IN (
			SELECT id FROM passkey_challenges WHERE purpose = 'authentication'
			ORDER BY expires_at, rowid LIMIT ?
		)`,
	).run(count - MAX_CHALLENGES)
}

/**
 * Remembers a challenge and returns the id for the cookie, which is what ties the answer to the
 * browser that asked.
 */
export function createChallenge(db: Database, input: Binding & { challenge: string }): string {
	const id = randomBytes(32).toString('base64url')

	// Swept here, where rows are made: the table then never holds more than five minutes of them
	deleteExpiredChallenges(db)

	// A session answers one prompt at a time: a new one takes the place of the one before it, so the
	// challenges for adding a passkey never outnumber the sessions
	if (input.sessionId !== null) {
		db.query('DELETE FROM passkey_challenges WHERE session_id = ? AND purpose = ?').run(
			input.sessionId,
			input.purpose,
		)
	}

	db.query(
		'INSERT INTO passkey_challenges (id, purpose, challenge, session_id, expires_at) VALUES (?, ?, ?, ?, ?)',
	).run(id, input.purpose, input.challenge, input.sessionId, now() + CHALLENGE_TTL_SECONDS)

	if (input.purpose === 'authentication') {
		dropOldestSignInChallenges(db)
	}

	return id
}

/**
 * The challenge an answer has to carry, or null when the id is unknown, expired, or was made for
 * something else. Deleted by the same statement that reads it, so a challenge is answered once
 * whether or not the answer turns out to be good, and two answers sent together can't both get it.
 */
export function takeChallenge(db: Database, id: string, expected: Binding): string | null {
	const row = db
		.query<ChallengeRow, [string]>(
			'DELETE FROM passkey_challenges WHERE id = ? RETURNING purpose, challenge, session_id, expires_at',
		)
		.get(id)

	if (
		!row ||
		row.expires_at <= now() ||
		row.purpose !== expected.purpose ||
		row.session_id !== expected.sessionId
	) {
		return null
	}

	return row.challenge
}
