import { describe, expect, it, mock } from 'bun:test'

import { ENGINE_HEADER, UNREACHABLE } from '#/server/engine'

import { createEngineApi, UNREADABLE } from './client'

const SETTINGS = { secret: 'engine-secret', url: 'http://127.0.0.1:7575' }

describe('createEngineApi', () => {
	it('asks each route of the API with the secret and the reader’s cookie', async () => {
		const asked: string[] = []

		const sent: Headers[] = []

		const send = mock(async (url: string, init: RequestInit) => {
			asked.push(new URL(url).pathname)
			sent.push(new Headers(init.headers))

			return Response.json({})
		})

		const api = createEngineApi(SETTINGS, send)

		const reader = new Request('http://localhost/', { headers: { Cookie: 'octarr_session=t' } })

		await api.services(reader)
		await api.home(reader)
		await api.apps(reader)
		await api.config(reader)
		await api.healerStatus(reader)
		await api.healerOverview(reader)
		await api.healerLibrary(reader)
		await api.healerQueue(reader)
		await api.downloadsStatus(reader)

		expect(asked).toEqual([
			'/api/v1/core/services',
			'/api/v1/core/home',
			'/api/v1/core/apps',
			'/api/v1/core/config',
			'/api/v1/healer/status',
			'/api/v1/healer/overview',
			'/api/v1/healer/library',
			'/api/v1/healer/queue',
			'/api/v1/downloads/status',
		])
		expect(sent.map((headers) => headers.get(ENGINE_HEADER))).toEqual(
			Array.from({ length: 9 }, () => SETTINGS.secret),
		)
		expect(sent[0]?.get('Cookie')).toBe('octarr_session=t')
	})

	it('asks for the downloads with the list’s query and a transfer’s path escaped', async () => {
		const asked: string[] = []

		const send = mock(async (url: string, _init: RequestInit) => {
			const address = new URL(url)

			asked.push(`${address.pathname}${address.search}`)

			return Response.json({})
		})

		const api = createEngineApi(SETTINGS, send)

		const reader = new Request('http://localhost/')

		await api.downloadsTransfers(reader, new URLSearchParams())
		await api.downloadsTransfers(reader, new URLSearchParams({ state: 'seeding', q: 'a b' }))
		await api.downloadsTransfer(reader, 'my client', 'a/b')

		expect(asked).toEqual([
			'/api/v1/downloads/transfers',
			'/api/v1/downloads/transfers?state=seeding&q=a+b',
			'/api/v1/downloads/transfers/my%20client/a%2Fb',
		])
	})

	it('hands the answer on as the engine sent it', async () => {
		const status = { beats: 2, lastBeatAt: 1_765_700_000_000, apps: [] }

		const send = mock(async (_url: string, _init: RequestInit) => Response.json(status))

		const answer = await createEngineApi(SETTINGS, send).healerStatus(new Request('http://x/'))

		expect(answer).toEqual({ ok: true, data: status })
	})

	it('hands a refusal on with its status and its words', async () => {
		const send = mock(async (_url: string, _init: RequestInit) =>
			Response.json({ code: 'service_off', message: 'Healer is off.' }, { status: 404 }),
		)

		const answer = await createEngineApi(SETTINGS, send).healerStatus(new Request('http://x/'))

		expect(answer).toEqual({ ok: false, status: 404, message: 'Healer is off.' })
	})

	it('takes an answer that is not JSON for a failure, not a crash', async () => {
		const send = mock(async (_url: string, _init: RequestInit) => new Response('<html>'))

		const answer = await createEngineApi(SETTINGS, send).home(new Request('http://x/'))

		expect(answer).toEqual(UNREADABLE)
	})

	it('says the engine is unreachable when nothing answers', async () => {
		const send = mock(async (_url: string, _init: RequestInit) => {
			throw new TypeError('connection refused')
		})

		const answer = await createEngineApi(SETTINGS, send).home(new Request('http://x/'))

		expect(answer).toEqual(UNREACHABLE)
	})
})
