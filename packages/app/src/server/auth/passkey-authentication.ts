import type { Database } from 'bun:sqlite'

import {
	generateAuthenticationOptions,
	verifyAuthenticationResponse,
	type AuthenticationResponseJSON,
	type PublicKeyCredentialRequestOptionsJSON,
} from '@simplewebauthn/server'
import { isoBase64URL } from '@simplewebauthn/server/helpers'

import { NO_CHALLENGE, refusal, UNCHECKED, type Ceremony, type Refusal } from './ceremony'
import { createChallenge, takeChallenge } from './challenges'
import { findPasskey, type StoredPasskey } from './passkeys'
import type { RelyingParty } from './relying-party'

/** Starts a sign-in. No passkey is named, so the browser offers whichever ones it holds for this site. */
export async function beginAuthentication(
	db: Database,
	rp: RelyingParty,
): Promise<Ceremony<PublicKeyCredentialRequestOptionsJSON>> {
	const options = await generateAuthenticationOptions({
		rpID: rp.id,
		userVerification: 'required',
	})

	const challengeId = createChallenge(db, {
		purpose: 'authentication',
		challenge: options.challenge,
		sessionId: null,
	})

	return { challengeId, options }
}

export interface AuthenticationAnswer {
	/** From the cookie the options were sent with. */
	challengeId: string | null
	response: AuthenticationResponseJSON
}

/** A sign-in that checked out. Nothing is written yet: see `recordPasskeyUse`. */
export interface VerifiedAuthentication {
	ok: true
	passkey: StoredPasskey
	/** The counter the authenticator reported, to store in place of the one this was checked against. */
	counter: number
	backedUp: boolean
}

/**
 * Checks an authenticator's answer to a sign-in challenge against the passkey it names. The
 * library refuses an answer without user verification, and one whose counter did not move past the
 * stored one unless both are zero, which is how an authenticator that doesn't count reports.
 */
export async function finishAuthentication(
	db: Database,
	rp: RelyingParty,
	answer: AuthenticationAnswer,
): Promise<VerifiedAuthentication | Refusal> {
	const { response } = answer

	const challenge =
		answer.challengeId === null
			? null
			: takeChallenge(db, answer.challengeId, { purpose: 'authentication', sessionId: null })

	if (challenge === null) {
		return refusal(NO_CHALLENGE)
	}

	const passkey = findPasskey(db, response.id)

	if (passkey === null) {
		return refusal('no such passkey')
	}

	// A discoverable passkey answers with the user it was made for, who must be the one it is stored under
	const userHandle = isoBase64URL.toUTF8String(response.response.userHandle ?? '')

	if (userHandle !== passkey.userId) {
		return refusal('the passkey answered for another user')
	}

	try {
		const { verified, authenticationInfo } = await verifyAuthenticationResponse({
			response,
			expectedChallenge: challenge,
			expectedOrigin: rp.origin,
			expectedRPID: rp.id,
			credential: passkey,
			requireUserVerification: true,
		})

		return verified
			? {
					ok: true,
					passkey,
					counter: authenticationInfo.newCounter,
					backedUp: authenticationInfo.credentialBackedUp,
				}
			: refusal('the signature does not match')
	} catch (error) {
		return refusal(error instanceof Error ? error.message : UNCHECKED)
	}
}
