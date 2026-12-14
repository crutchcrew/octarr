import { invariant } from '@crutchcrew/invariant'
import type { AstroCookies } from 'astro'

import { clientAddress, trustList } from '#/server/client-address'
import { config } from '#/server/config'
import { db } from '#/server/db'

import { createAttemptLimiter } from './attempts'
import { hashPassword, passwordProblem, verifyPassword } from './password'
import {
	createSession,
	deleteExpiredSessions,
	resolveSession,
	revokeOtherSessions,
	revokeSession,
	SESSION_TTL_SECONDS,
	type ResolvedSession,
} from './sessions'
import { createSetupCode, matchesSetupCode } from './setup'
import {
	countUsers,
	createUser,
	findUserForSignIn,
	passwordHashOf,
	replacePasswordHash,
	usernameProblem,
} from './users'

const COOKIE = 'octarr_session'

const attempts = createAttemptLimiter()

export const trustedProxies = trustList(config.trustProxy)

const setupCode = createSetupCode(config.setupToken)

// Once an account exists it stays that way, so the answer is only looked up until then
let accountExists = countUsers(db) > 0

if (!accountExists && config.setupToken === undefined) {
	invariant.log(`[setup] No account yet. Open /setup and enter this code: ${setupCode}`)
}

deleteExpiredSessions(db)

export function hasAccount(): boolean {
	accountExists ||= countUsers(db) > 0

	return accountExists
}

function setCookie(cookies: AstroCookies, token: string, secure: boolean): void {
	cookies.set(COOKIE, token, {
		path: '/',
		httpOnly: true,
		// Lax, not strict: a link from a notification or another site must still land signed in
		sameSite: 'lax',
		secure,
		maxAge: SESSION_TTL_SECONDS,
	})
}

/** The signed-in user of a request. Extending a session also pushes the cookie's expiry out. */
export function currentSession(cookies: AstroCookies, secure: boolean): ResolvedSession | null {
	const token = cookies.get(COOKIE)?.value

	if (token === undefined || token === '') {
		return null
	}

	const session = resolveSession(db, token)

	if (session?.extended === true) {
		setCookie(cookies, token, secure)
	}

	return session
}

export interface Context {
	cookies: AstroCookies
	request: Request
	/** Whether browsers reach the site over HTTPS, which decides the cookie's `Secure` flag. */
	secure: boolean
}

export function startSession(context: Context, userId: string): void {
	const token = createSession(db, userId, context.request.headers.get('User-Agent'))

	setCookie(context.cookies, token, context.secure)
}

export function signOut(cookies: AstroCookies, sessionId: string | null): void {
	if (sessionId !== null) {
		revokeSession(db, sessionId)
	}

	cookies.delete(COOKIE, { path: '/' })
}

export interface Failure {
	ok: false
	status: number
	message: string
}

export type Outcome = { ok: true } | Failure

export function tooManyAttempts(wait: number): Failure {
	return {
		ok: false,
		status: 429,
		message: `Too many attempts. Try again in ${Math.ceil(wait / 60)} min.`,
	}
}

interface Credentials {
	username: string
	password: string
}

/**
 * Checks a username and password and, when they match, opens a session on the response. `peer` is
 * the address the connection came from.
 */
export async function signIn(
	context: Context,
	input: Credentials & { peer: string },
): Promise<Outcome> {
	const address = clientAddress(context.request, input.peer, trustedProxies)
	const wait = attempts.retryAfter(input.username, address)

	if (wait > 0) {
		return tooManyAttempts(wait)
	}

	// Counted before the slow password check, so attempts sent together can't all slip past the limit
	attempts.recordAttempt(input.username, address)

	const found = findUserForSignIn(db, input.username)
	const matches = await verifyPassword(input.password, found?.passwordHash ?? null)

	// The password may have been changed while it was being checked, which also signed out the other
	// devices. The session only opens if the hash that matched is still the user's.
	const opened =
		found !== null &&
		matches &&
		db
			.transaction(() => {
				if (passwordHashOf(db, found.user.id) !== found.passwordHash) {
					return false
				}

				startSession(context, found.user.id)

				return true
			})
			.immediate()

	if (!opened) {
		// One message for every case, so the form doesn't say which usernames exist
		return { ok: false, status: 401, message: "That username and password don't match." }
	}

	attempts.recordSuccess(input.username, address)

	return { ok: true }
}

/** Creates the first account, an admin, and signs it in. Refused once any account exists. */
export async function setUp(
	context: Context,
	input: Credentials & { code: string },
): Promise<Outcome> {
	if (hasAccount()) {
		return { ok: false, status: 409, message: 'Setup is already done. Sign in instead.' }
	}

	if (!matchesSetupCode(setupCode, input.code)) {
		return { ok: false, status: 403, message: "That setup code isn't right." }
	}

	const problem = usernameProblem(input.username) ?? passwordProblem(input.password)

	if (problem !== null) {
		return { ok: false, status: 422, message: problem }
	}

	const passwordHash = await hashPassword(input.password)

	// Two setups can race past the checks above; the database decides, and the loser is told.
	// Immediate, so the count is taken under the write lock.
	const user = db
		.transaction(() =>
			countUsers(db) === 0
				? createUser(db, { username: input.username, passwordHash, role: 'admin' })
				: null,
		)
		.immediate()

	if (user === null) {
		return { ok: false, status: 409, message: 'Setup is already done. Sign in instead.' }
	}

	accountExists = true
	startSession(context, user.id)

	return { ok: true }
}

/** Changes the user's password and signs out their other devices. */
export async function changePassword(
	session: ResolvedSession,
	input: { current: string; next: string },
): Promise<Outcome> {
	const current = passwordHashOf(db, session.user.id)

	if (!(await verifyPassword(input.current, current))) {
		return { ok: false, status: 403, message: "That isn't your current password." }
	}

	const problem = passwordProblem(input.next)

	if (problem !== null) {
		return { ok: false, status: 422, message: problem }
	}

	const next = await hashPassword(input.next)

	// Written only if the password is still the one checked above, and together with the sign-out of
	// the other devices: a second change or a sign-in running at the same moment can't get between.
	const changed = db
		.transaction(() => {
			if (!replacePasswordHash(db, session.user.id, { from: current, to: next })) {
				return false
			}

			revokeOtherSessions(db, session.user.id, session.id)

			return true
		})
		.immediate()

	if (!changed) {
		return {
			ok: false,
			status: 409,
			message: 'Your password was just changed elsewhere. Try again.',
		}
	}

	return { ok: true }
}

export type { User } from './users'
