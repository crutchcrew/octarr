import { describe, expect, it } from 'bun:test'

import { counted, ending, mergeStatus, reclaim, requestStage, steps } from './outcomes'

describe('outcome labels', () => {
	it('lays every stage out in order, stamped where the request reached it', () => {
		const laid = steps([
			{ stage: 'approved', at: 2000 },
			{ stage: 'requested', at: 1000 },
			{ stage: 'later_stage', at: 3000 },
		])

		expect(laid.slice(0, 3)).toEqual([
			{ stage: 'requested', at: 1000 },
			{ stage: 'approved', at: 2000 },
			{ stage: 'monitored', at: null },
		])
		expect(laid.at(-2)).toEqual({ stage: 'complete', at: null })
		expect(laid.at(-1)).toEqual({ stage: 'later_stage', at: 3000 })
		expect(laid).toHaveLength(9)
	})

	it('names the stages, endings, merges and reasons of the outcome pages', () => {
		expect(requestStage('in_library')).toEqual({ label: 'In the library', variant: 'success' })
		expect(requestStage('rewound')).toEqual({ label: 'Rewound', variant: 'neutral' })
		expect(ending('failed').variant).toBe('destructive')
		expect(ending('declined').label).toBe('Declined')
		expect(mergeStatus('blocked')).toEqual({ label: 'Blocked', variant: 'warning' })
		expect(reclaim('superseded').label).toBe('Superseded')
		expect(reclaim('orphan').variant).toBe('warning')
	})

	it('counts a noun in the singular for one', () => {
		expect([counted(0, 'episode'), counted(1, 'episode'), counted(2, 'episode')]).toEqual([
			'0 episodes',
			'1 episode',
			'2 episodes',
		])
	})
})
