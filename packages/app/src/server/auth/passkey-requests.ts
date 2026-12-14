import { invariant } from '@crutchcrew/invariant'
import type {
	AuthenticationResponseJSON,
	PublicKeyCredentialCreationOptionsJSON,
	PublicKeyCredentialRequestOptionsJSON,
	RegistrationResponseJSON,
} from '@simplewebauthn/server'
import type { AstroCookies } from 'astro'

import { clientAddress } from '#/server/client-address'
import { config } from '#/server/config'
import { db } from '#/server/db'

import {
	startSession,
	tooManyAttempts,
	trustedProxies,
	type Context,
	type Failure,
	type Outcome,
} from '.'
import { createAttemptLimiter } from './attempts'
import { CHALLENGE_TTL_SECONDS } from './challenges'
import { beginAuthentication, finishAuthentication } from './passkey-authentication'
import { beginRegistration, finishRegistration } from './passkey-registration'
import {
	listPasskeys,
	MAX_PASSKEYS,
	recordPasskeyUse,
	removePasskey,
	type Passkey,
} from './passkeys'
import { relyingParty } from './relying-party'
import type { ResolvedSession } from './sessions'

/** Holds the id of the challenge a passkey prompt is answering, so only the browser that asked can answer. */
const COOKIE = 'octarr_passkey_challenge'

/** The passkey endpoints, the only place the challenge cookie is sent to. */
const PATH = '/api/passkeys'

// Passkey sign-ins name no username, so they are counted per address alone, and apart from the
// password attempts: whatever is typed into the password form can't use up an address's passkey attempts
const attempts = createAttemptLimiter()

/** Stands where the username does in the count of password attempts. */
const ANY_PASSKEY = ''

/** An outcome that carries something back when it goes well. */
export type Answer<Value> = { ok: true; value: Value } | Failure

const NO_HOST: Failure = {
	ok: false,
	status: 400,
	message: "Passkeys need a request that names the site's host.",
}

const TOO_MANY_PASSKEYS: Failure = {
	ok: false,
	status: 409,
	message: `You already have ${MAX_PASSKEYS} passkeys. Remove one to add another.`,
}

function setChallengeCookie(context: Context, id: string): void {
	context.cookies.set(COOKIE, id, {
		path: PATH,
		httpOnly: true,
		// Strict: only our own pages start a passkey prompt, so no other site ever needs this sent
		sameSite: 'strict',
		secure: context.secure,
		maxAge: CHALLENGE_TTL_SECONDS,
	})
}

/** The challenge id of a request. The cookie goes with it: a challenge is answered once. */
function takeChallengeCookie(cookies: AstroCookies): string | null {
	const id = cookies.get(COOKIE)?.value ?? null

	cookies.delete(COOKIE, { path: PATH })

	return id
}

/**
 * Why a passkey was turned down goes to the log and not to the browser. It is usually an address
 * that doesn't match the one octarr sees, which nobody could work out from the message on the page.
 */
function logRefusal(what: string, reason: string): void {
	// Quoted and cut short, so text an authenticator's answer carried can't start a log line of its
	// own or fill the log
	invariant.log(`[passkeys] ${what}: ${JSON.stringify(reason.slice(0, 200))}`)
}

export function passkeysOf(session: ResolvedSession): Passkey[] {
	return listPasskeys(db, session.user.id)
}

/** What the browser needs to make a passkey for the signed-in user. */
export async function passkeyRegistrationOptions(
	context: Context,
	session: ResolvedSession,
): Promise<Answer<PublicKeyCredentialCreationOptionsJSON>> {
	const rp = relyingParty(context.request, config.publicOrigin)

	if (rp === null) {
		return NO_HOST
	}

	const ceremony = await beginRegistration(db, rp, session)

	if (ceremony === null) {
		return TOO_MANY_PASSKEYS
	}

	setChallengeCookie(context, ceremony.challengeId)

	return { ok: true, value: ceremony.options }
}

/** Adds the passkey the browser made to the signed-in user. */
export async function registerPasskey(
	context: Context,
	input: { session: ResolvedSession; response: RegistrationResponseJSON; name: string },
): Promise<Outcome> {
	const rp = relyingParty(context.request, config.publicOrigin)

	if (rp === null) {
		return NO_HOST
	}

	const result = await finishRegistration(db, rp, {
		...input,
		challengeId: takeChallengeCookie(context.cookies),
	})

	if (result.ok) {
		return { ok: true }
	}

	if (result.full === true) {
		return TOO_MANY_PASSKEYS
	}

	logRefusal(`No passkey added for ${input.session.user.username}`, result.reason)

	return { ok: false, status: 400, message: "That passkey couldn't be added. Try again." }
}

/** Removes one of the user's passkeys. Their sessions stay, the ones it opened included. */
export function forgetPasskey(session: ResolvedSession, id: string): void {
	removePasskey(db, session.user.id, id)
}

/** What the browser needs to ask for a passkey. Open to anyone: it says nothing about any account. */
export async function passkeySignInOptions(
	context: Context,
): Promise<Answer<PublicKeyCredentialRequestOptionsJSON>> {
	const rp = relyingParty(context.request, config.publicOrigin)

	if (rp === null) {
		return NO_HOST
	}

	const ceremony = await beginAuthentication(db, rp)

	setChallengeCookie(context, ceremony.challengeId)

	return { ok: true, value: ceremony.options }
}

/**
 * Checks a passkey's answer and, when it holds, opens a session on the response. `peer` is the
 * address the connection came from.
 */
export async function signInWithPasskey(
	context: Context,
	input: { response: AuthenticationResponseJSON; peer: string },
): Promise<Outcome> {
	const rp = relyingParty(context.request, config.publicOrigin)

	if (rp === null) {
		return NO_HOST
	}

	const address = clientAddress(context.request, input.peer, trustedProxies)
	const wait = attempts.retryAfter(ANY_PASSKEY, address)

	if (wait > 0) {
		return tooManyAttempts(wait)
	}

	// Counted before the signature check, so attempts sent together can't all slip past the limit
	attempts.recordAttempt(ANY_PASSKEY, address)

	const checked = await finishAuthentication(db, rp, {
		challengeId: takeChallengeCookie(context.cookies),
		response: input.response,
	})

	// The passkey may have been removed or used again while its answer was being checked. The session
	// only opens if the counter the answer was checked against is still the stored one.
	const opened =
		checked.ok &&
		db
			.transaction(() => {
				const recorded = recordPasskeyUse(db, checked.passkey.id, {
					userId: checked.passkey.userId,
					from: checked.passkey.counter,
					to: checked.counter,
					backedUp: checked.backedUp,
				})

				if (!recorded) {
					return false
				}

				startSession(context, checked.passkey.userId)

				return true
			})
			.immediate()

	if (!opened) {
		logRefusal(
			'Passkey sign-in refused',
			checked.ok ? 'the passkey was removed or used meanwhile' : checked.reason,
		)

		// One message for every case, so the answer doesn't say whether a passkey is known here
		return { ok: false, status: 401, message: "That passkey can't sign you in." }
	}

	attempts.recordSuccess(ANY_PASSKEY, address)

	return { ok: true }
}
