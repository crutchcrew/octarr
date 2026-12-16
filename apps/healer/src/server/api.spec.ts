import { describe, expect, it, mock } from 'bun:test'

import { ENGINE_HEADER } from '@octarr/core/server/engine'
import { createTransport } from '@octarr/core/server/engine/transport'

import { createHealerApi } from './api'

const SETTINGS = { secret: 'engine-secret', url: 'http://127.0.0.1:7575' }

describe('createHealerApi', () => {
	it('asks each healer route with the engine secret and the reader’s cookie', async () => {
		const asked: string[] = []
		const sent: Headers[] = []

		const send = mock(async (url: string, init: RequestInit) => {
			asked.push(new URL(url).pathname)
			sent.push(new Headers(init.headers))

			return Response.json({})
		})

		const api = createHealerApi(createTransport(SETTINGS, send))
		const reader = new Request('http://localhost/', { headers: { Cookie: 'octarr_session=t' } })

		await api.healerStatus(reader)
		await api.healerOverview(reader)
		await api.healerLibrary(reader)
		await api.healerQueue(reader)
		await api.healerTimeline(reader)
		await api.healerMerges(reader)
		await api.healerSpace(reader)

		expect(asked).toEqual([
			'/api/v1/healer/status',
			'/api/v1/healer/overview',
			'/api/v1/healer/library',
			'/api/v1/healer/queue',
			'/api/v1/healer/timeline',
			'/api/v1/healer/merges',
			'/api/v1/healer/space',
		])
		expect(sent.map((headers) => headers.get(ENGINE_HEADER))).toEqual(
			Array.from({ length: 7 }, () => SETTINGS.secret),
		)
		expect(sent[0]?.get('Cookie')).toBe('octarr_session=t')
	})

	it('reads a mapping review and sends a mapping to the healer as the page’s own write', async () => {
		const calls: { path: string; init: RequestInit }[] = []

		const send = mock(async (url: string, init: RequestInit) => {
			calls.push({ path: new URL(url).pathname, init })

			return Response.json({ approved: true, decisionId: 'd1', problems: [], outcome: null })
		})

		const api = createHealerApi(createTransport(SETTINGS, send))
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

	it('asks the healer’s explanations with their queries and an incident’s key escaped', async () => {
		const asked: string[] = []

		const send = mock(async (url: string, _init: RequestInit) => {
			const address = new URL(url)

			asked.push(`${address.pathname}${address.search}`)

			return Response.json({})
		})

		const api = createHealerApi(createTransport(SETTINGS, send))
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
})
