import { describe, expect, it, mock } from 'bun:test'

import { createTransport } from '@octarr/core/server/engine/transport'

import { createLibraryApi } from './library'

describe('createLibraryApi', () => {
	it('asks the engine for the list, one title and the transfers under way', async () => {
		const asked: string[] = []

		const send = mock(async (url: string) => {
			asked.push(url)

			return Response.json({})
		})

		const api = createLibraryApi(
			createTransport({ secret: 'engine-secret', url: 'http://127.0.0.1:7575' }, send),
		)

		const reader = new Request('http://localhost/')

		await api.content(reader, new URLSearchParams({ status: 'issues' }))
		await api.title(reader, { app: 'my sonarr', kind: 'series', id: '7' })
		await api.active(reader)

		expect(asked).toEqual([
			'http://127.0.0.1:7575/api/v1/healer/content?status=issues',
			'http://127.0.0.1:7575/api/v1/healer/content/my%20sonarr/series/7',
			'http://127.0.0.1:7575/api/v1/downloads/active',
		])
	})
})
