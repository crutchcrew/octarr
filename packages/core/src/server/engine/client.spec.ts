import { describe, expect, it, mock } from 'bun:test'

import * as v from 'valibot'

import { ENGINE_HEADER, UNREACHABLE } from '../engine'
import { createEngineApi, UNREADABLE } from './client'

const SETTINGS = { secret: 'engine-secret', url: 'http://127.0.0.1:7575' }

describe('createEngineApi', () => {
	it('asks each core route of the API with the secret and the reader’s cookie', async () => {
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

		expect(asked).toEqual([
			'/api/v1/core/services',
			'/api/v1/core/home',
			'/api/v1/core/apps',
			'/api/v1/core/config',
		])
		expect(sent.map((headers) => headers.get(ENGINE_HEADER))).toEqual(
			Array.from({ length: 4 }, () => SETTINGS.secret),
		)
		expect(sent[0]?.get('Cookie')).toBe('octarr_session=t')
	})

	it('reads the kernel under the API and writes to it under the internal routes', async () => {
		const asked: { method: string; url: string; body: unknown }[] = []

		const Body = v.optional(v.string(), 'null')

		const send = mock(async (url: string, init: RequestInit) => {
			const { pathname, search } = new URL(url)
			const body: unknown = JSON.parse(v.parse(Body, init.body))

			asked.push({ method: init.method ?? 'GET', url: `${pathname}${search}`, body })

			return Response.json({})
		})

		const api = createEngineApi(SETTINGS, send)

		const reader = new Request('http://localhost/', { headers: { Cookie: 'octarr_session=t' } })

		await api.ledger(reader, new URLSearchParams({ status: 'shadow' }))
		await api.ledger(reader, new URLSearchParams())
		await api.action(reader, 'a/b')
		await api.decisions(reader)
		await api.oneTap(reader, 'v1.a.b')
		await api.changeMode(reader, { op: 'set_mode', mode: 'auto' })
		await api.undo(reader, 'a/b', true)
		await api.answer(reader, 'd1', { choice: 'approve', remember: null, confirmed: true })
		await api.answerOneTap(reader, 'v1.a.b')

		expect(asked).toEqual([
			{ method: 'GET', url: '/api/v1/core/actions?status=shadow', body: null },
			{ method: 'GET', url: '/api/v1/core/actions', body: null },
			{ method: 'GET', url: '/api/v1/core/actions/a%2Fb', body: null },
			{ method: 'GET', url: '/api/v1/core/decisions', body: null },
			{ method: 'GET', url: '/api/v1/core/decisions/one-tap?token=v1.a.b', body: null },
			{
				method: 'POST',
				url: '/internal/core/actions/mode',
				body: { op: 'set_mode', mode: 'auto' },
			},
			{ method: 'POST', url: '/internal/core/actions/a%2Fb/undo', body: { confirmed: true } },
			{
				method: 'POST',
				url: '/internal/core/decisions/d1/answer',
				body: { choice: 'approve', remember: null, confirmed: true },
			},
			{ method: 'POST', url: '/internal/core/decisions/one-tap', body: { token: 'v1.a.b' } },
		])
	})

	it('hands the answer on as the engine sent it', async () => {
		const status = { navigation: [], services: [] }

		const send = mock(async (_url: string, _init: RequestInit) => Response.json(status))

		const answer = await createEngineApi(SETTINGS, send).services(new Request('http://x/'))

		expect(answer).toEqual({ ok: true, data: status })
	})

	it('hands a refusal on with its status and its words', async () => {
		const send = mock(async (_url: string, _init: RequestInit) =>
			Response.json({ code: 'service_off', message: 'Service is off.' }, { status: 404 }),
		)

		const answer = await createEngineApi(SETTINGS, send).services(new Request('http://x/'))

		expect(answer).toEqual({ ok: false, status: 404, message: 'Service is off.' })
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
