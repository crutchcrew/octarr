import { describe, expect, it } from 'bun:test'

import type { TransferVerdict } from '#/server/engine/api/core-verdicts'

import { verdictLabel, verdictsById, verdictsOf } from './verdicts'

describe('transfer verdicts', () => {
	it('groups the verdicts by transfer, whatever case the id is in, and leaves out healthy ones', () => {
		const base: TransferVerdict = {
			id: 'ab01',
			verdict: 'superseded',
			summary: 'Replaced by pack Example.Pack.',
			items: [],
			strikes: null,
			incident: null,
			decision: null,
			by: 'healer',
		}

		const byId = verdictsById([
			base,
			{ ...base, id: 'CD02', verdict: 'dead', summary: 'Receives nothing.' },
			{ ...base, id: 'ef03', verdict: 'healthy' },
		])

		expect(verdictsOf(byId, 'AB01').map((one) => one.verdict)).toEqual(['superseded'])
		expect(verdictsOf(byId, 'cd02').map((one) => one.verdict)).toEqual(['dead'])
		expect(verdictsOf(byId, 'ef03')).toEqual([])
		expect(verdictsOf(byId, 'unknown')).toEqual([])
	})

	it('gives every verdict a word and a tone', () => {
		expect(verdictLabel('blocked_import')).toEqual({
			label: 'Import blocked',
			variant: 'destructive',
		})
		expect(verdictLabel('slow_swarm').label).toBe('Slow swarm')
		expect(verdictLabel('superseded').variant).toBe('info')
	})
})
