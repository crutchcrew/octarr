import { describe, expect, it, mock } from 'bun:test'
import { Buffer } from 'node:buffer'

import {
	cameThroughEngine,
	createEngineClient,
	ENGINE_HEADER,
	engineSettings,
	EVENTS_VERSION_HEADER,
	eventsVersionOf,
	moved,
	NO_ENGINE,
	readEngineSettings,
	UNREACHABLE,
	USER_HEADER,
	userOf,
} from './engine'

const SECRET = '5f2d0c4be1a94b7d8c3e6f1a2b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e'

const SETTINGS = { secret: SECRET, url: 'http://127.0.0.1:7575' }

function request(headers: Record<string, string> = {}): Request {
	return new Request('http://localhost/login', { headers })
}

/** A value as the engine puts it in the user header. */
function encoded(value: Record<string, string | number> | string): string {
	return Buffer.from(JSON.stringify(value)).toString('base64url')
}

/** A request with `value` where the engine names the signed-in user. */
function naming(value: string): Request {
	return request({ [USER_HEADER]: value })
}

describe('the engine', () => {
	it('lets a request through that carries the secret', () => {
		expect(cameThroughEngine(request({ [ENGINE_HEADER]: SECRET }), SECRET)).toBe(true)
		expect(cameThroughEngine(request({ 'x-octarr-engine': SECRET }), SECRET)).toBe(true)
	})

	it('refuses a request without the header', () => {
		expect(cameThroughEngine(request(), SECRET)).toBe(false)
		expect(cameThroughEngine(request({ Authorization: `Bearer ${SECRET}` }), SECRET)).toBe(false)
	})

	it('refuses a wrong secret, whatever its length', () => {
		const wrongEnd = `${SECRET.slice(0, -1)}0`

		for (const sent of ['', 'guess', wrongEnd, SECRET.slice(0, -1), `${SECRET}0`, ` ${SECRET}x`]) {
			expect(cameThroughEngine(request({ [ENGINE_HEADER]: sent }), SECRET)).toBe(false)
		}
	})

	it('compares the whole value, not a part of it', () => {
		const twice = `${SECRET}, ${SECRET}`
		const shouted = SECRET.toUpperCase()

		expect(cameThroughEngine(request({ [ENGINE_HEADER]: twice }), SECRET)).toBe(false)
		expect(cameThroughEngine(request({ [ENGINE_HEADER]: shouted }), SECRET)).toBe(false)
	})

	it('does not run without the engine that hands it its two settings', () => {
		const handed = { OCTARR_ENGINE_SECRET: SECRET, OCTARR_ENGINE_URL: SETTINGS.url }

		expect(readEngineSettings(handed)).toEqual(SETTINGS)
		expect(engineSettings(handed)).toEqual(SETTINGS)

		for (const source of [
			{},
			{ OCTARR_ENGINE_SECRET: SECRET },
			{ OCTARR_ENGINE_URL: SETTINGS.url },
			{ OCTARR_ENGINE_SECRET: '', OCTARR_ENGINE_URL: SETTINGS.url },
		]) {
			expect(readEngineSettings(source)).toBeNull()
			expect(() => engineSettings(source)).toThrow(NO_ENGINE)
		}
	})

	it('reads who the engine says is signed in', () => {
		const user = {
			id: '0b9c1f0e-6f0a-4c0e-9d53-0d2f8f6f0a11',
			username: 'alex',
			role: 'admin',
		} as const

		const named = userOf(naming(encoded(user)))
		const withMore = userOf(naming(encoded({ ...user, more: 1 })))

		expect(named).toEqual(user)
		expect(withMore).toEqual(user)
		expect(userOf(request())).toBeNull()
	})

	it('takes nobody as signed in from a header it cannot read', () => {
		const unknownRole = encoded({ id: 'id', username: 'alex', role: 'owner' })

		for (const sent of ['', 'alex', '{"username":"alex"}', encoded('alex'), unknownRole]) {
			expect(userOf(naming(sent))).toBeNull()
		}
	})

	it('asks with the secret and what the engine said about the visitor, and nothing else of theirs', async () => {
		const answer = { ok: true as const, setCookie: ['octarr_session=t; Path=/'], location: '/' }

		const asked: { url: string; method: string; headers: Record<string, string>; body: string }[] =
			[]

		const send = mock(async (url: string, init: RequestInit) => {
			const sent = new Request(url, init)

			asked.push({
				url: sent.url,
				method: sent.method,
				headers: Object.fromEntries(sent.headers),
				body: await sent.text(),
			})

			return Response.json(answer)
		})

		const client = createEngineClient(SETTINGS, send)

		const visitor = request({
			Cookie: 'octarr_session=abc',
			'User-Agent': 'Firefox',
			'X-Forwarded-For': '203.0.113.9',
			'X-Forwarded-Proto': 'https',
			[USER_HEADER]: 'someone',
			Authorization: 'Bearer token',
		})

		const outcome = await client.signIn(visitor, {
			username: 'alex',
			password: 'correct horse battery',
			next: '/settings/account',
		})

		expect(outcome).toEqual(answer)
		expect(asked).toEqual([
			{
				url: 'http://127.0.0.1:7575/internal/auth/sign-in',
				method: 'POST',
				headers: {
					'content-type': 'application/json',
					cookie: 'octarr_session=abc',
					'user-agent': 'Firefox',
					'x-forwarded-for': '203.0.113.9',
					'x-forwarded-proto': 'https',
					'x-octarr-engine': SECRET,
				},
				body: '{"username":"alex","password":"correct horse battery","next":"/settings/account"}',
			},
		])
	})

	it('has a route for each thing a page asks', async () => {
		const asked: string[] = []

		const send = mock(async (url: string, _init: RequestInit) => {
			asked.push(new URL(url).pathname)

			return Response.json({
				ok: true,
				setCookie: [],
				location: '/',
				passkeys: [],
				version: 1,
				streams: 0,
			})
		})

		const client = createEngineClient(SETTINGS, send)

		await client.signIn(request(), { username: 'a', password: 'b', next: null })
		await client.setUp(request(), { code: 'c', username: 'a', password: 'b' })
		await client.changePassword(request(), { current: 'a', next: 'b' })
		await client.signOut(request())
		await client.passkeys(request())
		await client.events(request())
		await client.publishTestEvent(request())
		await client.tokens(request())
		await client.createToken(request(), {
			name: 'ci',
			agent: 'ops-bot',
			scopes: ['read'],
			expiresInDays: null,
		})
		await client.revokeToken(request(), { id: '0123456789abcdef' })

		expect(asked).toEqual([
			'/internal/auth/sign-in',
			'/internal/auth/set-up',
			'/internal/auth/change-password',
			'/internal/auth/sign-out',
			'/internal/auth/passkeys',
			'/internal/events',
			'/internal/events/test',
			'/internal/auth/tokens',
			'/internal/auth/tokens/create',
			'/internal/auth/tokens/revoke',
		])
	})

	it('reads the version of the event bus the engine sent, and nothing else', () => {
		expect(eventsVersionOf(request({ [EVENTS_VERSION_HEADER]: '4294967297' }))).toBe('4294967297')

		for (const sent of ['', '-1', '1.5', '1e9', 'seven', '12345678901234567']) {
			expect(eventsVersionOf(request({ [EVENTS_VERSION_HEADER]: sent }))).toBeNull()
		}

		expect(eventsVersionOf(request())).toBeNull()
	})

	it('hands a refusal on with its status and its words', async () => {
		const refusal = {
			ok: false as const,
			status: 429,
			message: 'Too many attempts. Try again in 15 min.',
		}

		const send = mock(async (_url: string, _init: RequestInit) => Response.json(refusal))
		const client = createEngineClient(SETTINGS, send)

		const outcome = await client.signIn(request(), { username: 'a', password: 'b', next: null })

		expect(outcome).toEqual(refusal)
	})

	it('reads the passkeys of the account page, with their times in milliseconds', async () => {
		const passkey = {
			id: 'abc',
			name: 'MacBook',
			transports: ['internal'],
			backedUp: true,
			createdAt: 1_800_000_000_000,
			lastUsedAt: null,
		}

		const send = mock(async (_url: string, _init: RequestInit) =>
			Response.json({ ok: true, setCookie: [], passkeys: [passkey] }),
		)

		const client = createEngineClient(SETTINGS, send)

		const outcome = await client.passkeys(request())

		expect(outcome).toEqual({ ok: true as const, setCookie: [], passkeys: [passkey] })
	})

	it('says so when the engine does not answer', async () => {
		const send = mock(async (_url: string, _init: RequestInit): Promise<Response> => {
			throw new Error('connection refused')
		})

		const client = createEngineClient(SETTINGS, send)

		const outcome = await client.signOut(request())

		expect(outcome).toEqual(UNREACHABLE)
	})

	it('says so when the engine answers in a shape it does not know', async () => {
		const answers = [
			new Response('Not found\n', { status: 404 }),
			Response.json({ ok: true }),
			Response.json({ ok: true, setCookie: [], location: '/' }, { status: 500 }),
		]

		const send = mock(
			async (_url: string, _init: RequestInit) => answers.shift() ?? Response.error(),
		)

		const client = createEngineClient(SETTINGS, send)

		const missing = await client.signOut(request())
		const odd = await client.signOut(request())
		const failed = await client.signOut(request())

		expect([missing, odd, failed]).toEqual([UNREACHABLE, UNREACHABLE, UNREACHABLE])
	})

	it('relays every cookie the engine set with the way on', () => {
		const response = moved({
			location: '/settings/account',
			setCookie: ['octarr_session=t; Path=/; HttpOnly', 'other=1; Path=/'],
		})

		expect(response.status).toBe(303)
		expect(response.headers.get('Location')).toBe('/settings/account')
		expect(response.headers.getSetCookie()).toEqual([
			'octarr_session=t; Path=/; HttpOnly',
			'other=1; Path=/',
		])
	})
})
