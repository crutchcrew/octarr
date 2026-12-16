import { describe, expect, it, mock } from 'bun:test'

import * as v from 'valibot'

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
		await api.healerTimeline(reader)
		await api.healerMerges(reader)
		await api.healerSpace(reader)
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
			'/api/v1/healer/timeline',
			'/api/v1/healer/merges',
			'/api/v1/healer/space',
			'/api/v1/downloads/status',
		])
		expect(sent.map((headers) => headers.get(ENGINE_HEADER))).toEqual(
			Array.from({ length: 12 }, () => SETTINGS.secret),
		)
		expect(sent[0]?.get('Cookie')).toBe('octarr_session=t')
	})

	it('reads a mapping review and sends a mapping to the healer as the page’s own write', async () => {
		const calls: { path: string; init: RequestInit }[] = []

		const send = mock(async (url: string, init: RequestInit) => {
			calls.push({ path: new URL(url).pathname, init })

			return Response.json({ approved: true, decisionId: 'd1', problems: [], outcome: null })
		})

		const api = createEngineApi(SETTINGS, send)

		const reader = new Request('http://localhost/', { headers: { Cookie: 'octarr_session=t' } })

		await api.mapping(reader, 'r/1')
		await api.mappingOfDecision(reader, 'd1')

		const taken = await api.submitMapping(reader, 'r1', {
			fingerprint: 'print',
			mapping: { f1: '101' },
		})

		const [read, lookup, write] = calls
		const headers = new Headers(write.init.headers)

		expect(read.path).toBe('/api/v1/healer/mapping/r%2F1')
		expect(lookup.path).toBe('/api/v1/healer/mapping/by-decision/d1')
		expect(write.path).toBe('/api/v1/healer/mapping/r1')
		expect(write.init.method).toBe('POST')
		expect(write.init.body).toBe('{"fingerprint":"print","mapping":{"f1":"101"}}')
		expect(headers.get('Sec-Fetch-Site')).toBe('same-origin')
		expect(headers.get(ENGINE_HEADER)).toBe(SETTINGS.secret)
		expect(headers.get('Cookie')).toBe('octarr_session=t')
		expect(taken.ok && taken.data.decisionId).toBe('d1')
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

	it('asks the healer’s explanations with their queries and an incident’s key escaped', async () => {
		const asked: string[] = []

		const send = mock(async (url: string, _init: RequestInit) => {
			const address = new URL(url)

			asked.push(`${address.pathname}${address.search}`)

			return Response.json({})
		})

		const api = createEngineApi(SETTINGS, send)

		const reader = new Request('http://localhost/')

		await api.healerIncidents(reader, new URLSearchParams())
		await api.healerIncidents(reader, new URLSearchParams({ status: 'all', cause: 'F-Q9' }))
		await api.healerIncident(reader, 'season:1:2:F-S1')
		await api.healerExplain(reader, new URLSearchParams({ q: 'a b', season: '1' }))
		await api.healerCompleteness(reader, new URLSearchParams())
		await api.healerCompleteness(reader, new URLSearchParams({ series: '4' }))

		expect(asked).toEqual([
			'/api/v1/healer/incidents',
			'/api/v1/healer/incidents?status=all&cause=F-Q9',
			'/api/v1/healer/incidents/season%3A1%3A2%3AF-S1',
			'/api/v1/healer/explain?q=a+b&season=1',
			'/api/v1/healer/completeness',
			'/api/v1/healer/completeness?series=4',
		])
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
