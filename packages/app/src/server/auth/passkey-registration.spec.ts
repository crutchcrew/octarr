import type { Database } from 'bun:sqlite'
import { describe, expect, it } from 'bun:test'

import { isoBase64URL } from '@simplewebauthn/server/helpers'
import * as v from 'valibot'

import { CreationOptions } from '#/lib/passkey-json'
import { createTestDatabase } from '#/server/db/testing'

import { beginAuthentication } from './passkey-authentication'
import { beginRegistration, finishRegistration } from './passkey-registration'
import { addPasskey, listPasskeys, MAX_PASSKEYS, removePasskey } from './passkeys'
import type { ResolvedSession } from './sessions'
import { createAuthenticator, reasonOf, RP, signedIn, type Authenticator } from './testing'

function setUp() {
	const db = createTestDatabase()

	return { db, session: signedIn(db, 'alex'), authenticator: createAuthenticator() }
}

/** Asks for the options to add a passkey, as the account page's script does first. */
async function begin(db: Database, session: ResolvedSession) {
	const ceremony = await beginRegistration(db, RP, session)

	if (ceremony === null) {
		throw new Error('The user has no room for another passkey')
	}

	return ceremony
}

interface Setting {
	db: Database
	session: ResolvedSession
	authenticator: Authenticator
}

/** Adds the authenticator's passkey to the session's user, the way the account page does. */
async function register({ db, session, authenticator }: Setting, name = '') {
	const { challengeId, options } = await begin(db, session)

	return finishRegistration(db, RP, {
		session,
		challengeId,
		response: authenticator.register(options),
		name,
	})
}

describe('adding a passkey', () => {
	it('stores the passkey the authenticator made, under the name that was typed', async () => {
		const setting = setUp()

		expect(await register(setting, '  MacBook ')).toEqual({ ok: true })
		expect(listPasskeys(setting.db, setting.session.user.id)).toMatchObject([
			{ id: setting.authenticator.id, name: 'MacBook', counter: 0, transports: ['internal'] },
		])
	})

	it('asks for a passkey that needs no username and checks who is using it', async () => {
		const { db, session } = setUp()

		const { options } = await begin(db, session)

		expect(options).toMatchObject({
			rp: { id: 'octarr.example', name: 'octarr' },
			user: { id: isoBase64URL.fromUTF8String(session.user.id), name: 'alex' },
			authenticatorSelection: { residentKey: 'required', userVerification: 'required' },
			attestation: 'none',
		})
	})

	it('names the passkeys the user already has, so an authenticator makes no second one', async () => {
		const setting = setUp()

		await register(setting)

		const { options } = await begin(setting.db, setting.session)

		expect(options.excludeCredentials).toEqual([
			{ id: setting.authenticator.id, type: 'public-key', transports: ['internal'] },
		])
	})

	it('sends options the page reads without losing what the browser acts on', async () => {
		const setting = setUp()

		await register(setting)

		const { options } = await begin(setting.db, setting.session)

		expect(options).toMatchObject(v.parse(CreationOptions, options))
	})

	it('takes one answer per challenge', async () => {
		const { db, session, authenticator } = setUp()
		const { challengeId, options } = await begin(db, session)
		const answer = { session, challengeId, response: authenticator.register(options), name: '' }

		expect(await finishRegistration(db, RP, answer)).toEqual({ ok: true })

		removePasskey(db, session.user.id, authenticator.id)

		expect(reasonOf(await finishRegistration(db, RP, answer))).toContain('challenge')
		expect(listPasskeys(db, session.user.id)).toEqual([])
	})

	it('spends the challenge on an answer it refuses', async () => {
		const { db, session, authenticator } = setUp()
		const { challengeId, options } = await begin(db, session)

		authenticator.origin = 'https://evil.example'

		const refused = await finishRegistration(db, RP, {
			session,
			challengeId,
			response: authenticator.register(options),
			name: '',
		})

		authenticator.origin = RP.origin

		const retried = await finishRegistration(db, RP, {
			session,
			challengeId,
			response: authenticator.register(options),
			name: '',
		})

		expect(reasonOf(refused)).toContain('origin')
		expect(reasonOf(retried)).toContain('challenge')
	})

	it('refuses an answer without the cookie, or to a challenge another session asked for', async () => {
		const { db, session, authenticator } = setUp()
		const other = signedIn(db, 'sam')
		const first = await begin(db, session)
		const second = await begin(db, session)

		const withoutCookie = await finishRegistration(db, RP, {
			session,
			challengeId: null,
			response: authenticator.register(first.options),
			name: '',
		})

		const fromOtherSession = await finishRegistration(db, RP, {
			session: other,
			challengeId: second.challengeId,
			response: authenticator.register(second.options),
			name: '',
		})

		expect(reasonOf(withoutCookie)).toContain('challenge')
		expect(reasonOf(fromOtherSession)).toContain('challenge')
		expect(listPasskeys(db, other.user.id)).toEqual([])
	})

	it('refuses a sign-in challenge as the challenge for adding a passkey', async () => {
		const { db, session, authenticator } = setUp()
		const { options } = await begin(db, session)
		const signIn = await beginAuthentication(db, RP)

		const result = await finishRegistration(db, RP, {
			session,
			challengeId: signIn.challengeId,
			response: authenticator.register({ ...options, challenge: signIn.options.challenge }),
			name: '',
		})

		expect(reasonOf(result)).toContain('challenge')
	})

	it('refuses a passkey made on another site, or for another site', async () => {
		const setting = setUp()
		const forOther = createAuthenticator({ id: 'evil.example', origin: RP.origin })

		expect(reasonOf(await register({ ...setting, authenticator: forOther }))).toContain('RP ID')

		setting.authenticator.origin = 'https://evil.example'

		expect(reasonOf(await register(setting))).toContain('origin')
	})

	it('refuses an authenticator that did not check who was using it', async () => {
		const setting = setUp()

		setting.authenticator.verifiesUser = false

		expect(reasonOf(await register(setting))).toContain('verification')
	})

	it('refuses a passkey that is already someone else’s', async () => {
		const setting = setUp()
		const other = signedIn(setting.db, 'sam')

		await register(setting)

		expect(reasonOf(await register({ ...setting, session: other }))).toContain('already')
		expect(listPasskeys(setting.db, other.user.id)).toEqual([])
	})

	it('stops at the most passkeys one user may have', async () => {
		const { db, session, authenticator } = setUp()
		const { challengeId, options } = await begin(db, session)

		for (let count = 0; count < MAX_PASSKEYS; count += 1) {
			addPasskey(db, {
				id: `passkey-${count}`,
				userId: session.user.id,
				publicKey: new Uint8Array([1]),
				counter: 0,
				transports: [],
				backupEligible: false,
				backedUp: false,
				name: 'Passkey',
			})
		}

		// The challenge was handed out while there was still room
		const late = await finishRegistration(db, RP, {
			session,
			challengeId,
			response: authenticator.register(options),
			name: '',
		})

		expect(late).toMatchObject({ ok: false, full: true })
		expect(await beginRegistration(db, RP, session)).toBeNull()
		expect(listPasskeys(db, session.user.id)).toHaveLength(MAX_PASSKEYS)
	})
})
