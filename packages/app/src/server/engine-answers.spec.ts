import { describe, expect, it } from 'bun:test'

import * as v from 'valibot'

import { CreatedTokenAnswer, TokensAnswer } from './engine-answers'

describe('engine answers', () => {
	it('reads a list of tokens, with or without the times and the agent a token may lack', () => {
		const listed = {
			ok: true,
			setCookie: [],
			tokens: [
				{
					id: '0123456789abcdef',
					name: 'ci',
					scopes: ['read', 'act:a1'],
					createdBy: 'alex',
					agent: null,
					createdAt: 1,
					lastUsedAt: null,
					expiresAt: 2,
					revokedAt: null,
				},
				{
					id: 'fedcba9876543210',
					name: 'bot',
					scopes: ['read'],
					createdBy: 'alex',
					agent: 'ops-bot',
					createdAt: 3,
					lastUsedAt: 4,
					expiresAt: null,
					revokedAt: null,
				},
			],
			scopes: ['read', 'act:a1', 'act:a2', 'approve'],
			defaultScopes: ['read', 'act:a1'],
		}

		const parsed = v.safeParse(TokensAnswer, listed)

		expect(parsed.success).toBe(true)
	})

	it('refuses a token list that leaves a field out', () => {
		const listed = {
			ok: true,
			setCookie: [],
			tokens: [{ id: '0123456789abcdef', name: 'ci', scopes: ['read'] }],
			scopes: [],
			defaultScopes: [],
		}

		const parsed = v.safeParse(TokensAnswer, listed)

		expect(parsed.success).toBe(false)
	})

	it('reads a new token only with the token itself', () => {
		const made = v.safeParse(CreatedTokenAnswer, {
			ok: true,
			setCookie: [],
			id: '0123456789abcdef',
			token: 'oct_0123456789abcdef_secret',
		})

		const missing = v.safeParse(CreatedTokenAnswer, {
			ok: true,
			setCookie: [],
			id: '0123456789abcdef',
		})

		expect(made.success).toBe(true)
		expect(missing.success).toBe(false)
	})
})
