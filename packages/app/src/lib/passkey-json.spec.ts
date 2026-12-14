import { describe, expect, it } from 'bun:test'

import * as v from 'valibot'

import { AuthenticationBody, RegistrationBody } from './passkey-json'

const CREDENTIAL = { id: 'abc', rawId: 'abc', type: 'public-key' } as const

/** A registration as a browser posts it, with `changes` to what the authenticator answered. */
function registration(changes: { transports?: string[]; attestationObject?: string } = {}) {
	return {
		response: {
			...CREDENTIAL,
			response: { clientDataJSON: 'e30', attestationObject: 'oA', ...changes },
		},
	}
}

describe('passkey JSON', () => {
	it('reads what a browser posts after making a passkey, and leaves the rest behind', () => {
		const posted = {
			name: 'MacBook',
			response: {
				...CREDENTIAL,
				authenticatorAttachment: 'platform',
				clientExtensionResults: { credProps: { rk: true } },
				response: {
					clientDataJSON: 'e30',
					attestationObject: 'oA',
					transports: ['internal', 'hybrid'],
					publicKeyAlgorithm: -7,
				},
			},
		}

		expect(v.parse(RegistrationBody, posted)).toEqual({
			name: 'MacBook',
			response: {
				...CREDENTIAL,
				clientExtensionResults: {},
				response: {
					clientDataJSON: 'e30',
					attestationObject: 'oA',
					transports: ['internal', 'hybrid'],
				},
			},
		})
	})

	it('goes without a name and without transports', () => {
		expect(v.parse(RegistrationBody, registration())).toMatchObject({
			name: '',
			response: { clientExtensionResults: {}, response: { transports: [] } },
		})
	})

	it('drops a transport it does not know and keeps the rest', () => {
		const parsed = v.parse(RegistrationBody, registration({ transports: ['usb', 'a,b', 'new'] }))

		expect(parsed.response.response.transports).toEqual(['usb'])
	})

	it('refuses an answer that is no passkey, or far too large to be one', () => {
		const wrongType = { response: { ...registration().response, type: 'password' } }
		const huge = registration({ attestationObject: 'a'.repeat(20_000) })

		expect(v.safeParse(RegistrationBody, wrongType).success).toBe(false)
		expect(v.safeParse(RegistrationBody, huge).success).toBe(false)
		expect(v.safeParse(RegistrationBody, { name: 'MacBook' }).success).toBe(false)
	})

	it('reads what a browser posts after a passkey answered, with or without a way back', () => {
		const response = {
			...CREDENTIAL,
			clientExtensionResults: {},
			response: { clientDataJSON: 'e30', authenticatorData: 'AA', signature: 'AA' },
		}

		expect(v.parse(AuthenticationBody, { response, next: null })).toEqual({ next: null, response })
		expect(v.parse(AuthenticationBody, { response })).toEqual({ next: null, response })
		expect(v.parse(AuthenticationBody, { response, next: '/settings' }).next).toBe('/settings')
	})
})
