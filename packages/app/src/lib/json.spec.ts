import { describe, expect, it } from 'bun:test'

import * as v from 'valibot'

import { readJson, refused } from './json'

const Body = v.object({ name: v.string() })

function post(body: string): Request {
	return new Request('http://localhost/api', { method: 'POST', body })
}

describe('JSON requests', () => {
	it('reads a body of the expected shape', async () => {
		expect(await readJson(post('{"name":"MacBook","extra":1}'), Body)).toEqual({ name: 'MacBook' })
	})

	it('reads nothing from a body of another shape, or one that is not JSON', async () => {
		expect(await readJson(post('{"name":1}'), Body)).toBeNull()
		expect(await readJson(post('name=MacBook'), Body)).toBeNull()
		expect(await readJson(post(''), Body)).toBeNull()
	})

	it('answers a refusal with its status and a message to show', async () => {
		const response = refused({ status: 409, message: 'Too many.' })

		expect(response.status).toBe(409)
		expect(await response.json()).toEqual({ message: 'Too many.' })
	})
})
