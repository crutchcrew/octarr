import { describe, expect, it } from 'bun:test'

import * as v from 'valibot'

import { CreationOptions, Refused, RequestOptions, SignedIn } from './passkey-json'

/** The options for making a passkey, as the engine answers them. */
function creation(excludeCredentials: unknown[] = []) {
	return {
		rp: { id: 'octarr.example', name: 'octarr' },
		user: { id: 'AAECAwQFBgcICQoLDA0ODw', name: 'alex', displayName: 'alex' },
		challenge: 'Y2hhbGxlbmdl',
		pubKeyCredParams: [
			{ alg: -7, type: 'public-key' },
			{ alg: -257, type: 'public-key' },
		],
		timeout: 60_000,
		attestation: 'none',
		excludeCredentials,
		authenticatorSelection: {
			residentKey: 'required',
			requireResidentKey: true,
			userVerification: 'required',
		},
		extensions: { credProps: true },
	}
}

describe('passkey JSON', () => {
	it('reads the options for making a passkey without losing what the browser acts on', () => {
		const sent = creation([{ id: 'abc', type: 'public-key', transports: ['internal', 'hybrid'] }])

		expect(sent).toEqual(v.parse(CreationOptions, sent))
	})

	it('drops a transport it does not know and keeps the rest', () => {
		const sent = creation([{ id: 'abc', type: 'public-key', transports: ['usb', 'a,b', 'new'] }])

		expect(v.parse(CreationOptions, sent).excludeCredentials).toEqual([
			{ id: 'abc', type: 'public-key', transports: ['usb'] },
		])
	})

	it('reads the options for asking for a passkey, which name none', () => {
		const sent = {
			challenge: 'Y2hhbGxlbmdl',
			rpId: 'octarr.example',
			timeout: 60_000,
			userVerification: 'required',
		}

		expect(sent).toEqual(v.parse(RequestOptions, sent))
		expect(v.safeParse(RequestOptions, { ...sent, userVerification: 'sometimes' }).success).toBe(
			false,
		)
	})

	it('reads where a sign-in leads, and the words of a refusal', () => {
		expect(v.parse(SignedIn, { location: '/settings/account' })).toEqual({
			location: '/settings/account',
		})
		expect(v.parse(Refused, { message: "That passkey can't sign you in." })).toEqual({
			message: "That passkey can't sign you in.",
		})
		expect(v.safeParse(SignedIn, { message: 'no' }).success).toBe(false)
	})
})
