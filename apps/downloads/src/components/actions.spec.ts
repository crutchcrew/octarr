import { describe, expect, it } from 'bun:test'

import type { Outcome } from '@octarr/core/api/core-actions'
import type { DecisionAnswer, ProposalItem } from '@octarr/core/server/engine/client'

import { type ActionApi, PLAYBOOKS, runTransferAction, transferActionOf } from './actions'

function form(fields: Record<string, string>): FormData {
	const data = new FormData()

	for (const [name, value] of Object.entries(fields)) {
		data.set(name, value)
	}

	return data
}

function outcome(result: Outcome['result'], more: Partial<Outcome> = {}): Outcome {
	return { result, actionId: 'row-1', decisionId: null, guard: null, message: null, ...more }
}

const HASH = '0123456789abcdef0123456789abcdef01234567'

describe('the actions of a transfer page', () => {
	it('reads one action aimed at the one transfer the page shows', () => {
		const read = transferActionOf(
			form({ playbook: 'reorder', to: 'top', target: 'everything' }),
			'torrents',
			HASH,
		)

		expect(read).toEqual({
			ok: true,
			value: {
				item: {
					playbook: 'reorder',
					target: { kind: 'download', id: HASH },
					description: `Move in the queue the transfer ${HASH} of torrents`,
					params: { client: 'torrents', to: 'top' },
				},
				destructive: false,
				confirmed: false,
			},
		})
	})

	it('names the place a move starts from when the page showed one', () => {
		const up = transferActionOf(form({ playbook: 'reorder', to: 'up', from: '3' }), 'daemon', HASH)

		const odd = transferActionOf(
			form({ playbook: 'reorder', to: 'down', from: 'later' }),
			'daemon',
			HASH,
		)

		expect(up.ok && up.value.item.params).toEqual({ client: 'daemon', to: 'up', from: 3 })
		expect(odd.ok && odd.value.item.params).toEqual({ client: 'daemon', to: 'down' })
	})

	it('refuses a playbook it does not offer, and a move nowhere', () => {
		expect(transferActionOf(form({ playbook: 'remove-all' }), 'torrents', HASH).ok).toBe(false)
		expect(transferActionOf(form({ playbook: 'add-magnet' }), 'torrents', HASH).ok).toBe(false)
		expect(
			transferActionOf(form({ playbook: 'reorder', to: 'sideways' }), 'torrents', HASH).ok,
		).toBe(false)
		expect(PLAYBOOKS).not.toContain('remove-all')
	})

	it('marks a removal with data as destructive, and confirmed only when the reader said so', () => {
		const unconfirmed = transferActionOf(form({ playbook: 'remove-with-data' }), 'torrents', HASH)

		const confirmed = transferActionOf(
			form({ playbook: 'remove-with-data', confirmed: 'true' }),
			'torrents',
			HASH,
		)

		expect(unconfirmed.ok && unconfirmed.value).toMatchObject({
			destructive: true,
			confirmed: false,
		})
		expect(confirmed.ok && confirmed.value).toMatchObject({ destructive: true, confirmed: true })
	})

	it('gives the decision the kernel asks for in person, confirmed as the reader confirmed', async () => {
		const answers: { id: string; answer: DecisionAnswer }[] = []
		const proposed: ProposalItem[][] = []

		const api: ActionApi = {
			propose: async (_request, _service, items) => {
				proposed.push(items)

				return {
					ok: true,
					data: { outcomes: [outcome('needs_decision', { decisionId: 'decision-1' })] },
				}
			},
			answer: async (_request, id, answer) => {
				answers.push({ id, answer })

				return { ok: true, data: { outcome: outcome('succeeded') } }
			},
		}

		const item: ProposalItem = {
			playbook: 'remove-with-data',
			target: { kind: 'download', id: HASH },
			description: 'Remove',
			params: { client: 'torrents' },
		}

		const done = await runTransferAction(api, new Request('http://localhost/'), {
			item,
			confirmed: true,
		})

		expect(proposed).toEqual([[item]])
		expect(answers).toEqual([
			{ id: 'decision-1', answer: { choice: 'approve', remember: null, confirmed: true } },
		])
		expect(done.ok && done.data.done).toBe(true)
	})

	it('answers nothing when the kernel needs no decision', async () => {
		let answered = false

		const api: ActionApi = {
			propose: async () => ({ ok: true, data: { outcomes: [outcome('shadow')] } }),
			answer: async () => {
				answered = true

				return { ok: false, status: 500, message: 'not asked' }
			},
		}

		const done = await runTransferAction(api, new Request('http://localhost/'), {
			item: {
				playbook: 'pause',
				target: { kind: 'download', id: HASH },
				description: 'Pause',
				params: { client: 'torrents' },
			},
			confirmed: false,
		})

		expect(answered).toBe(false)
		expect(done.ok && done.data.done).toBe(false)
		expect(done.ok && done.data.message).toContain('shadow')
	})
})
