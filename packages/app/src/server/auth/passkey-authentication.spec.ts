import type { Database } from 'bun:sqlite'
import { describe, expect, it } from 'bun:test'

import { isoBase64URL } from '@simplewebauthn/server/helpers'
import * as v from 'valibot'

import { RequestOptions } from '#/lib/passkey-json'
import { createTestDatabase } from '#/server/db/testing'

import { beginAuthentication, finishAuthentication } from './passkey-authentication'
import { beginRegistration, finishRegistration } from './passkey-registration'
import { recordPasskeyUse, removePasskey } from './passkeys'
import type { ResolvedSession } from './sessions'
import { createAuthenticator, reasonOf, RP, signedIn, type Authenticator } from './testing'

/** Adds the authenticator's passkey to the session's user. */
async function register(db: Database, session: ResolvedSession, authenticator: Authenticator) {
	const ceremony = await beginRegistration(db, RP, session)

	if (ceremony === null) {
		throw new Error('The user has no room for another passkey')
	}

	const added = await finishRegistration(db, RP, {
		session,
		challengeId: ceremony.challengeId,
		response: authenticator.register(ceremony.options),
		name: '',
	})

	if (!added.ok) {
		throw new Error(added.reason)
	}
}

/** A database with one user, who has the passkey of the authenticator that comes with it. */
async function setUp(counts = false) {
	const db = createTestDatabase()
	const session = signedIn(db, 'alex')
	const authenticator = createAuthenticator(RP, counts)

	await register(db, session, authenticator)

	return { db, session, authenticator }
}

/** Signs in with the authenticator's passkey, the way the sign-in page does. */
async function authenticate(db: Database, authenticator: Authenticator) {
	const { challengeId, options } = await beginAuthentication(db, RP)

	return finishAuthentication(db, RP, {
		challengeId,
		response: authenticator.authenticate(options),
	})
}

describe('signing in with a passkey', () => {
	it('finds the user of the passkey that answered', async () => {
		const { db, session, authenticator } = await setUp()

		expect(await authenticate(db, authenticator)).toMatchObject({
			ok: true,
			passkey: { id: authenticator.id, userId: session.user.id },
			counter: 0,
		})
	})

	it('names no passkey, and asks the authenticator to check who is using it', async () => {
		const { db } = await setUp()

		const { options } = await beginAuthentication(db, RP)

		expect(options).toMatchObject({ rpId: 'octarr.example', userVerification: 'required' })
		expect(options.allowCredentials).toBeUndefined()
		expect(options).toMatchObject(v.parse(RequestOptions, options))
	})

	it('takes one answer per challenge', async () => {
		const { db, authenticator } = await setUp()
		const { challengeId, options } = await beginAuthentication(db, RP)
		const answer = { challengeId, response: authenticator.authenticate(options) }

		expect(await finishAuthentication(db, RP, answer)).toMatchObject({ ok: true })
		expect(reasonOf(await finishAuthentication(db, RP, answer))).toContain('challenge')
	})

	it('spends the challenge on an answer it refuses', async () => {
		const { db, authenticator } = await setUp()
		const { challengeId, options } = await beginAuthentication(db, RP)
		const stranger = createAuthenticator()

		const refused = await finishAuthentication(db, RP, {
			challengeId,
			response: stranger.authenticate(options),
		})

		const retried = await finishAuthentication(db, RP, {
			challengeId,
			response: authenticator.authenticate(options),
		})

		expect(reasonOf(refused)).toBe('no such passkey')
		expect(reasonOf(retried)).toContain('challenge')
	})

	it('refuses an answer without the cookie, or to a challenge made for adding a passkey', async () => {
		const { db, session, authenticator } = await setUp()
		const { options } = await beginAuthentication(db, RP)
		const adding = await beginRegistration(db, RP, session)

		const withoutCookie = await finishAuthentication(db, RP, {
			challengeId: null,
			response: authenticator.authenticate(options),
		})

		const wrongPurpose = await finishAuthentication(db, RP, {
			challengeId: adding?.challengeId ?? null,
			response: authenticator.authenticate({
				...options,
				challenge: adding?.options.challenge ?? '',
			}),
		})

		expect(reasonOf(withoutCookie)).toContain('challenge')
		expect(reasonOf(wrongPurpose)).toContain('challenge')
	})

	it('refuses an answer to a challenge that another browser was given', async () => {
		const { db, authenticator } = await setUp()
		const mine = await beginAuthentication(db, RP)
		const theirs = await beginAuthentication(db, RP)

		const result = await finishAuthentication(db, RP, {
			challengeId: mine.challengeId,
			response: authenticator.authenticate(theirs.options),
		})

		expect(reasonOf(result)).toContain('challenge')
	})

	it('refuses an answer made on another site', async () => {
		const { db, authenticator } = await setUp()

		authenticator.origin = 'https://evil.example'

		expect(reasonOf(await authenticate(db, authenticator))).toContain('origin')
	})

	it('refuses an authenticator that did not check who was using it', async () => {
		const { db, authenticator } = await setUp()

		authenticator.verifiesUser = false

		expect(reasonOf(await authenticate(db, authenticator))).toContain('verification')
	})

	it('refuses a counter that did not move past the stored one', async () => {
		const { db, authenticator } = await setUp(true)
		const first = await authenticate(db, authenticator)

		if (!first.ok) {
			throw new Error(first.reason)
		}

		recordPasskeyUse(db, authenticator.id, {
			userId: first.passkey.userId,
			from: first.passkey.counter,
			to: first.counter,
			backedUp: first.backedUp,
		})

		// A copy of the authenticator, made before that sign-in, counts on from where it was
		authenticator.counter = 0

		expect(first.counter).toBe(1)
		expect(reasonOf(await authenticate(db, authenticator))).toContain('counter')
		expect(await authenticate(db, authenticator)).toMatchObject({ ok: true, counter: 2 })
	})

	it('accepts an authenticator that does not count, time after time', async () => {
		const { db, authenticator } = await setUp()

		expect(await authenticate(db, authenticator)).toMatchObject({ ok: true, counter: 0 })
		expect(await authenticate(db, authenticator)).toMatchObject({ ok: true, counter: 0 })
	})

	it('refuses a signature made with another key', async () => {
		const { db, authenticator } = await setUp()
		const { challengeId, options } = await beginAuthentication(db, RP)
		const genuine = authenticator.authenticate(options)
		const forged = createAuthenticator().authenticate(options)

		const result = await finishAuthentication(db, RP, {
			challengeId,
			response: {
				...genuine,
				response: { ...genuine.response, signature: forged.response.signature },
			},
		})

		expect(reasonOf(result)).toContain('signature')
	})

	it('refuses a passkey that was removed', async () => {
		const { db, session, authenticator } = await setUp()

		removePasskey(db, session.user.id, authenticator.id)

		expect(reasonOf(await authenticate(db, authenticator))).toBe('no such passkey')
	})

	it('refuses a passkey that answers for another user than the one it is stored under', async () => {
		const { db, authenticator } = await setUp()
		const other = signedIn(db, 'sam')
		const { challengeId, options } = await beginAuthentication(db, RP)
		const response = authenticator.authenticate(options)

		response.response.userHandle = isoBase64URL.fromUTF8String(other.user.id)

		const result = await finishAuthentication(db, RP, { challengeId, response })

		expect(reasonOf(result)).toContain('another user')
	})
})
