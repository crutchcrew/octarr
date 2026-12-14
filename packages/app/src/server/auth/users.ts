import type { Database } from 'bun:sqlite'

export type Role = 'admin' | 'viewer'

export interface User {
	id: string
	username: string
	role: Role
}

interface UserRow extends User {
	password_hash: string | null
}

/** Letters, digits, dots, dashes and underscores: safe to show anywhere and easy to type. */
const USERNAME = /^[\w.-]{2,32}$/u

/** What is wrong with a new username, or null when it is acceptable. */
export function usernameProblem(value: string): string | null {
	return USERNAME.test(value) ? null : 'Use 2 to 32 letters, numbers, dots, dashes or underscores.'
}

export function countUsers(db: Database): number {
	return db.query<{ count: number }, []>('SELECT count(*) AS count FROM users').get()?.count ?? 0
}

export function createUser(
	db: Database,
	input: { username: string; passwordHash: string | null; role: Role },
): User {
	const user: User = { id: crypto.randomUUID(), username: input.username, role: input.role }

	db.query(
		'INSERT INTO users (id, username, password_hash, role, created_at) VALUES (?, ?, ?, ?, ?)',
	).run(user.id, user.username, input.passwordHash, user.role, Math.floor(Date.now() / 1000))

	return user
}

/** The user and their password hash by username, whatever its letter case. */
export function findUserForSignIn(
	db: Database,
	username: string,
): { user: User; passwordHash: string | null } | null {
	const row = db
		.query<UserRow, [string]>(
			'SELECT id, username, role, password_hash FROM users WHERE username = ?',
		)
		.get(username)

	return row
		? {
				user: { id: row.id, username: row.username, role: row.role },
				passwordHash: row.password_hash,
			}
		: null
}

export function passwordHashOf(db: Database, userId: string): string | null {
	return (
		db
			.query<{ password_hash: string | null }, [string]>(
				'SELECT password_hash FROM users WHERE id = ?',
			)
			.get(userId)?.password_hash ?? null
	)
}

/**
 * Replaces the password hash, but only while it is still `from`: the hash the caller checked the
 * current password against. False means it changed in between and nothing was written.
 */
export function replacePasswordHash(
	db: Database,
	userId: string,
	change: { from: string | null; to: string },
): boolean {
	const result = db
		.query('UPDATE users SET password_hash = ? WHERE id = ? AND password_hash IS ?')
		.run(change.to, userId, change.from)

	return result.changes > 0
}
