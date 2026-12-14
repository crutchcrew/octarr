import { CryptoHasher } from 'bun'
import type { Database } from 'bun:sqlite'
import { randomBytes } from 'node:crypto'

import type { User } from './users'

/** A session ends this long after its last use. */
export const SESSION_TTL_SECONDS = 30 * 24 * 60 * 60

/** A session in use is extended at most this often, so most requests only read. */
const TOUCH_AFTER_SECONDS = 60 * 60

export interface ResolvedSession {
	user: User
	/** The stored hash of the cookie's token: names the session without being able to open it. */
	id: string
	/** True when this request extended the session, so the cookie needs its new expiry too. */
	extended: boolean
}

function now(): number {
	return Math.floor(Date.now() / 1000)
}

function hashToken(token: string): string {
	return new CryptoHasher('sha256').update(token).digest('hex')
}

/** Opens a session and returns the token for the cookie. Only the token's hash is stored. */
export function createSession(db: Database, userId: string, userAgent: string | null): string {
	const token = randomBytes(32).toString('base64url')
	const createdAt = now()

	db.query(
		'INSERT INTO sessions (token_hash, user_id, created_at, last_seen_at, expires_at, user_agent) VALUES (?, ?, ?, ?, ?, ?)',
	).run(
		hashToken(token),
		userId,
		createdAt,
		createdAt,
		createdAt + SESSION_TTL_SECONDS,
		userAgent?.slice(0, 256) ?? null,
	)

	return token
}

interface SessionRow extends User {
	last_seen_at: number
	expires_at: number
}

/** The session a cookie's token opens, or null when it is unknown or has expired. */
export function resolveSession(db: Database, token: string): ResolvedSession | null {
	const id = hashToken(token)

	const row = db
		.query<SessionRow, [string]>(
			`SELECT users.id, users.username, users.role, sessions.last_seen_at, sessions.expires_at
			 FROM sessions JOIN users ON users.id = sessions.user_id
			 WHERE sessions.token_hash = ?`,
		)
		.get(id)

	const time = now()

	if (!row || row.expires_at <= time) {
		return null
	}

	const extended = time - row.last_seen_at >= TOUCH_AFTER_SECONDS

	if (extended) {
		db.query('UPDATE sessions SET last_seen_at = ?, expires_at = ? WHERE token_hash = ?').run(
			time,
			time + SESSION_TTL_SECONDS,
			id,
		)
	}

	return { user: { id: row.id, username: row.username, role: row.role }, id, extended }
}

/** Whether the session is still the user's and has not ended: for a write that must not outlive it. */
export function isOpenSession(db: Database, id: string, userId: string): boolean {
	const row = db
		.query<{ expires_at: number }, [string, string]>(
			'SELECT expires_at FROM sessions WHERE token_hash = ? AND user_id = ?',
		)
		.get(id, userId)

	return row !== null && row.expires_at > now()
}

export function revokeSession(db: Database, id: string): void {
	db.query('DELETE FROM sessions WHERE token_hash = ?').run(id)
}

/** Ends every session of the user but one: what a password change does to the other devices. */
export function revokeOtherSessions(db: Database, userId: string, keepId: string): number {
	return db.query('DELETE FROM sessions WHERE user_id = ? AND token_hash <> ?').run(userId, keepId)
		.changes
}

export function deleteExpiredSessions(db: Database): number {
	return db.query('DELETE FROM sessions WHERE expires_at <= ?').run(now()).changes
}
