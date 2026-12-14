import type { Database } from 'bun:sqlite'

import {
	generateRegistrationOptions,
	verifyRegistrationResponse,
	type PublicKeyCredentialCreationOptionsJSON,
	type RegistrationResponseJSON,
} from '@simplewebauthn/server'

import { NO_CHALLENGE, refusal, UNCHECKED, type Ceremony, type Refusal } from './ceremony'
import { createChallenge, takeChallenge } from './challenges'
import { addPasskey, listPasskeys, MAX_PASSKEYS, passkeyName } from './passkeys'
import type { RelyingParty } from './relying-party'
import type { ResolvedSession } from './sessions'

/** Starts adding a passkey to the session's user. Null when they already have as many as allowed. */
export async function beginRegistration(
	db: Database,
	rp: RelyingParty,
	session: ResolvedSession,
): Promise<Ceremony<PublicKeyCredentialCreationOptionsJSON> | null> {
	const existing = listPasskeys(db, session.user.id)

	if (existing.length >= MAX_PASSKEYS) {
		return null
	}

	const options = await generateRegistrationOptions({
		rpName: 'octarr',
		rpID: rp.id,
		userName: session.user.username,
		userDisplayName: session.user.username,
		// The user's id comes back with every sign-in. It is random, so it says nothing about them.
		userID: new TextEncoder().encode(session.user.id),
		// Nothing here depends on the make of the authenticator, so it isn't asked to prove one
		attestationType: 'none',
		// An authenticator that already holds a passkey for this user refuses to make a second
		excludeCredentials: existing.map(({ id, transports }) => ({ id, transports })),
		// Discoverable, so sign-in needs no username, and verified, so the passkey alone is enough
		authenticatorSelection: { residentKey: 'required', userVerification: 'required' },
	})

	const challengeId = createChallenge(db, {
		purpose: 'registration',
		challenge: options.challenge,
		sessionId: session.id,
	})

	return { challengeId, options }
}

export interface RegistrationAnswer {
	session: ResolvedSession
	/** From the cookie the options were sent with. */
	challengeId: string | null
	response: RegistrationResponseJSON
	/** What the user typed to tell this passkey from their others. May be empty. */
	name: string
}

/**
 * Checks the authenticator's answer and stores the passkey it made for the session's user. `full`
 * marks the one refusal the user is told the reason for: they have as many passkeys as allowed.
 */
export async function finishRegistration(
	db: Database,
	rp: RelyingParty,
	answer: RegistrationAnswer,
): Promise<{ ok: true } | (Refusal & { full?: true })> {
	const { session, response } = answer

	const challenge =
		answer.challengeId === null
			? null
			: takeChallenge(db, answer.challengeId, { purpose: 'registration', sessionId: session.id })

	if (challenge === null) {
		return refusal(NO_CHALLENGE)
	}

	try {
		const { registrationInfo } = await verifyRegistrationResponse({
			response,
			expectedChallenge: challenge,
			expectedOrigin: rp.origin,
			expectedRPID: rp.id,
			requireUserVerification: true,
		})

		if (!registrationInfo) {
			return refusal('the attestation does not verify')
		}

		const { credential } = registrationInfo

		const result = addPasskey(db, {
			id: credential.id,
			userId: session.user.id,
			publicKey: credential.publicKey,
			counter: credential.counter,
			transports: credential.transports ?? [],
			backupEligible: registrationInfo.credentialDeviceType === 'multiDevice',
			backedUp: registrationInfo.credentialBackedUp,
			name: passkeyName(answer.name),
			sessionId: session.id,
		})

		if (result === 'added') {
			return { ok: true }
		}

		if (result === 'full') {
			return { ...refusal('the user has as many passkeys as allowed'), full: true }
		}

		return refusal(
			result === 'taken'
				? 'the credential is already registered'
				: 'the session ended before the passkey was stored',
		)
	} catch (error) {
		return refusal(error instanceof Error ? error.message : UNCHECKED)
	}
}
