import { describe, expect, it, mock } from 'bun:test'

import { createTransport } from '@octarr/core/server/engine/transport'

import { createDownloadsApi } from './api'

const SETTINGS = { secret: 'engine-secret', url: 'http://127.0.0.1:7575' }

describe('createDownloadsApi', () => {
	it('asks for the downloads with the list’s query and a transfer’s path escaped', async () => {
		const asked: string[] = []

		const send = mock(async (url: string, _init: RequestInit) => {
			const address = new URL(url)

			asked.push(`${address.pathname}${address.search}`)

			return Response.json({})
		})

		const api = createDownloadsApi(createTransport(SETTINGS, send))

		const reader = new Request('http://localhost/')

		await api.status(reader)
		await api.transfers(reader, new URLSearchParams())
		await api.transfers(reader, new URLSearchParams({ state: 'seeding', q: 'a b' }))
		await api.transfer(reader, 'my client', 'a/b')
		await api.clients(reader)

		expect(asked).toEqual([
			'/api/v1/downloads/status',
			'/api/v1/downloads/transfers',
			'/api/v1/downloads/transfers?state=seeding&q=a+b',
			'/api/v1/downloads/transfers/my%20client/a%2Fb',
			'/api/v1/healer/clients',
		])
	})
})
