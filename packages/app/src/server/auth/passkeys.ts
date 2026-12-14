import type { Database } from 'bun:sqlite'

import { isOpenSession } from './sessions'

/** Passkeys one user may have. Far more than anyone needs, and it keeps the list and the table small. */
export const MAX_PASSKEYS = 20

export const PASSKEY_NAME_MAX_LENGTH = 64

/** A passkey as the account page lists it. */
export interface Passkey {
	/** The credential id the authenticator made up, in base64url. */
	id: string
	name: string
	/** How a browser can reach the authenticator, as the browser reported it when the passkey was added. */
	transports: string[]
	/** True when the passkey is synced to the user's other devices. */
	backedUp: boolean
	createdAt: number
	lastUsedAt: number | null
}

/** What checking a sign-in needs on top of that. */
export interface StoredPasskey extends Passkey {
	userId: string
	publicKey: Uint8Array<ArrayBuffer>
	counter: number
}

interface PasskeyRow {
	id: string
	user_id: string
	public_key: Uint8Array
	counter: number
	transports: string
	backed_up: number
	name: string
	created_at: number
	last_used_at: number | null
}

const COLUMNS =
	'id, user_id, public_key, counter, transports, backed_up, name, created_at, last_used_at'

function now(): number {
	return Math.floor(Date.now() / 1000)
}

function fromRow(row: PasskeyRow): StoredPasskey {
	return {
		id: row.id,
		userId: row.user_id,
		publicKey: new Uint8Array(row.public_key),
		counter: row.counter,
		transports: row.transports.split(',').filter(Boolean),
		backedUp: row.backed_up === 1,
		name: row.name,
		createdAt: row.created_at,
		lastUsedAt: row.last_used_at,
	}
}

/** The name a passkey is listed under: what was typed, tidied up, or a plain one when nothing was. */
export function passkeyName(typed: string): string {
	return typed.trim().replaceAll(/\s+/gu, ' ').slice(0, PASSKEY_NAME_MAX_LENGTH).trim() || 'Passkey'
}

/** The user's passkeys, oldest first. */
export function listPasskeys(db: Database, userId: string): StoredPasskey[] {
	return db
		.query<PasskeyRow, [string]>(
			`SELECT ${COLUMNS} FROM passkeys WHERE user_id = ? ORDER BY created_at, rowid`,
		)
		.all(userId)
		.map((row) => fromRow(row))
}

export function findPasskey(db: Database, id: string): StoredPasskey | null {
	const row = db.query<PasskeyRow, [string]>(`SELECT ${COLUMNS} FROM passkeys WHERE id = ?`).get(id)

	return row ? fromRow(row) : null
}

export interface NewPasskey {
	id: string
	userId: string
	publicKey: Uint8Array
	counter: number
	transports: string[]
	backupEligible: boolean
	backedUp: boolean
	name: string
	/** The session that is adding it. When given, the passkey is stored only while it is still open. */
	sessionId?: string
}

/**
 * Stores a passkey. `full` when the user already has as many as allowed, `taken` when the
 * credential is already someone's, `signed-out` when the session adding it ended while the
 * authenticator's answer was being checked. Immediate, so all of that is looked up under the write
 * lock: two additions sent together can't both squeeze past the limit, and a sign-out can't slip in
 * between the check and the write.
 */
export function addPasskey(
	db: Database,
	passkey: NewPasskey,
): 'added' | 'full' | 'taken' | 'signed-out' {
	return db
		.transaction(() => {
			if (
				passkey.sessionId !== undefined &&
				!isOpenSession(db, passkey.sessionId, passkey.userId)
			) {
				return 'signed-out'
			}

			const { count } = db
				.query<{ count: number }, [string]>(
					'SELECT count(*) AS count FROM passkeys WHERE user_id = ?',
				)
				.get(passkey.userId) ?? { count: 0 }

			if (count >= MAX_PASSKEYS) {
				return 'full'
			}

			const result = db
				.query(
					`INSERT INTO passkeys (id, user_id, public_key, counter, transports, backup_eligible, backed_up, name, created_at)
					 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO NOTHING`,
				)
				.run(
					passkey.id,
					passkey.userId,
					passkey.publicKey,
					passkey.counter,
					passkey.transports.join(','),
					Number(passkey.backupEligible),
					Number(passkey.backedUp),
					passkey.name,
					now(),
				)

			return result.changes > 0 ? 'added' : 'taken'
		})
		.immediate()
}

/**
 * Records a sign-in: the counter the authenticator reported, whether the passkey is backed up now,
 * and the time. Written only while the passkey is still that user's and its counter is still `from`,
 * the one the sign-in was checked against. False means it was removed or used in between, and
 * nothing was written.
 */
export function recordPasskeyUse(
	db: Database,
	id: string,
	use: { userId: string; from: number; to: number; backedUp: boolean },
): boolean {
	const result = db
		.query(
			'UPDATE passkeys SET counter = ?, backed_up = ?, last_used_at = ? WHERE id = ? AND user_id = ? AND counter = ?',
		)
		.run(use.to, Number(use.backedUp), now(), id, use.userId, use.from)

	return result.changes > 0
}

/** Removes one of the user's own passkeys. False when it isn't theirs or is already gone. */
export function removePasskey(db: Database, userId: string, id: string): boolean {
	return db.query('DELETE FROM passkeys WHERE id = ? AND user_id = ?').run(id, userId).changes > 0
}
