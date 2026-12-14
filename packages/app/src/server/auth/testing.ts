import type { Database } from 'bun:sqlite'
import { Buffer } from 'node:buffer'
import { createHash, generateKeyPairSync, randomBytes, sign } from 'node:crypto'

import type {
	AuthenticationResponseJSON,
	PublicKeyCredentialCreationOptionsJSON,
	PublicKeyCredentialRequestOptionsJSON,
	RegistrationResponseJSON,
} from '@simplewebauthn/server'
import { isoBase64URL, isoCBOR } from '@simplewebauthn/server/helpers'
import * as v from 'valibot'

import type { Refusal } from './ceremony'
import type { RelyingParty } from './relying-party'
import { createSession, resolveSession, type ResolvedSession } from './sessions'
import { createUser } from './users'

/** The site the specs' authenticators belong to. */
export const RP: RelyingParty = { id: 'octarr.example', origin: 'https://octarr.example' }

/** Creates a user and opens a session for them. */
export function signedIn(db: Database, username: string): ResolvedSession {
	const user = createUser(db, { username, passwordHash: null, role: 'admin' })
	const session = resolveSession(db, createSession(db, user.id, null))

	if (session === null) {
		throw new Error('The session that was just opened did not resolve')
	}

	return session
}

/** Why a ceremony's answer was refused, or an empty string when it wasn't. */
export function reasonOf(result: { ok: true } | Refusal): string {
	return result.ok ? '' : result.reason
}

// The bits of an authenticator's flags byte
const USER_PRESENT = 0x01

const USER_VERIFIED = 0x04

const HAS_CREDENTIAL = 0x40

const Coordinates = v.object({ x: v.string(), y: v.string() })

function sha256(data: string | Uint8Array): Buffer {
	return createHash('sha256').update(data).digest()
}

function bigEndian(value: number, bytes: number): Buffer {
	const buffer = Buffer.alloc(bytes)

	buffer.writeUIntBE(value, 0, bytes)

	return buffer
}

export interface Authenticator {
	/** The id of the one passkey it holds, in base64url. */
	id: string
	/** Its signature counter. A spec winds it back to play a copy of the authenticator. */
	counter: number
	/** Whether it checks who is using it, as a fingerprint reader or a PIN does. */
	verifiesUser: boolean
	/** The origin of the page that is asking. A spec changes it to play a page on another site. */
	origin: string
	/** Makes its passkey, as a browser would answer `navigator.credentials.create()`. */
	register: (options: PublicKeyCredentialCreationOptionsJSON) => RegistrationResponseJSON
	/** Signs with its passkey, as a browser would answer `navigator.credentials.get()`. */
	authenticate: (options: PublicKeyCredentialRequestOptionsJSON) => AuthenticationResponseJSON
}

/**
 * An authenticator in software, for specs: one ES256 passkey, answers in the shape a browser sends.
 * `counts` makes it count its signatures; without it the counter stays 0, as a synced passkey's does.
 */
export function createAuthenticator(rp = RP, counts = false): Authenticator {
	const { privateKey, publicKey } = generateKeyPairSync('ec', { namedCurve: 'P-256' })
	const point = v.parse(Coordinates, publicKey.export({ format: 'jwk' }))
	const credentialId = randomBytes(16)
	const id = credentialId.toString('base64url')

	// The public key as COSE: an EC2 key (1: 2) for ES256 (3: -7) on P-256 (-1: 1), then its point
	const coseKey = isoCBOR.encode(
		new Map<number, number | Uint8Array>([
			[1, 2],
			[3, -7],
			[-1, 1],
			[-2, isoBase64URL.toBuffer(point.x)],
			[-3, isoBase64URL.toBuffer(point.y)],
		]),
	)

	let userHandle = ''

	function clientData(type: string, challenge: string): string {
		return isoBase64URL.fromUTF8String(
			JSON.stringify({ type, challenge, origin: authenticator.origin, crossOrigin: false }),
		)
	}

	const authenticator: Authenticator = {
		id,
		counter: 0,
		verifiesUser: true,
		origin: rp.origin,
		register(options) {
			const flags = USER_PRESENT + HAS_CREDENTIAL + (authenticator.verifiesUser ? USER_VERIFIED : 0)

			const authData = Buffer.concat([
				sha256(rp.id),
				bigEndian(flags, 1),
				bigEndian(authenticator.counter, 4),
				// The model of the authenticator, which this one doesn't tell
				Buffer.alloc(16),
				bigEndian(credentialId.length, 2),
				credentialId,
				coseKey,
			])

			const attestationObject = isoCBOR.encode(
				new Map<string, string | Uint8Array | Map<string, never>>([
					['fmt', 'none'],
					['attStmt', new Map<string, never>()],
					['authData', new Uint8Array(authData)],
				]),
			)

			userHandle = options.user.id

			return {
				id,
				rawId: id,
				type: 'public-key',
				clientExtensionResults: {},
				response: {
					clientDataJSON: clientData('webauthn.create', options.challenge),
					attestationObject: isoBase64URL.fromBuffer(attestationObject),
					transports: ['internal'],
				},
			}
		},
		authenticate(options) {
			if (counts) {
				authenticator.counter += 1
			}

			const flags = USER_PRESENT + (authenticator.verifiesUser ? USER_VERIFIED : 0)

			const authData = Buffer.concat([
				sha256(rp.id),
				bigEndian(flags, 1),
				bigEndian(authenticator.counter, 4),
			])

			const clientDataJSON = clientData('webauthn.get', options.challenge)
			const signed = Buffer.concat([authData, sha256(isoBase64URL.toBuffer(clientDataJSON))])

			return {
				id,
				rawId: id,
				type: 'public-key',
				clientExtensionResults: {},
				response: {
					clientDataJSON,
					authenticatorData: authData.toString('base64url'),
					signature: sign('sha256', signed, privateKey).toString('base64url'),
					userHandle,
				},
			}
		},
	}

	return authenticator
}
