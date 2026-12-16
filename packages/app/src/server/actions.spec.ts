import { describe, expect, it } from 'bun:test'

import {
	decisionAnswerOf,
	modeChangeOf,
	outcomeMessage,
	ruleOffer,
	size,
	undoToConfirm,
	wantsJson,
} from './actions'
import type { ActionView } from './engine/api/core-actions'
import type { EngineApi } from './engine/client'

function form(fields: Record<string, string>): FormData {
	const data = new FormData()

	for (const [name, value] of Object.entries(fields)) {
		data.set(name, value)
	}

	return data
}

describe('the action pages', () => {
	it('reads the action an unconfirmed undo is about by its id, wherever it is in the ledger', async () => {
		const removal: ActionView = {
			id: 'old-removal',
			service: 'downloads',
			playbook: 'remove',
			class: 'a2',
			actor: { kind: 'playbook', id: null, principal: null },
			target: { kind: 'download', id: 'abc' },
			description: 'Remove abc',
			params: null,
			preview: null,
			destructive: true,
			status: 'succeeded',
			guardReason: null,
			result: null,
			undoable: true,
			undoDestroys: true,
			undoOf: null,
			decisionId: null,
			approvedBy: null,
			createdAt: 1,
			updatedAt: 1,
			completedAt: 1,
		}

		const asked: string[] = []

		const api: Pick<EngineApi, 'action'> = {
			action: async (_, id) => {
				asked.push(id)

				return id === removal.id
					? { ok: true, data: removal }
					: { ok: true, data: { ...removal, id, undoDestroys: false } }
			},
		}

		const request = new Request('http://localhost/ledger', { method: 'POST' })

		const found = [
			await undoToConfirm(api, request, form({ intent: 'undo', id: 'old-removal' })),
			await undoToConfirm(api, request, form({ intent: 'undo', id: 'a-pause' })),
			await undoToConfirm(
				api,
				request,
				form({ intent: 'undo', id: 'old-removal', confirmed: 'true' }),
			),
			await undoToConfirm(api, request, form({ intent: 'set-mode', id: 'old-removal' })),
		]

		expect(found.map((action) => action?.id ?? null)).toEqual(['old-removal', null, null, null])
		expect(asked).toEqual(['old-removal', 'a-pause'])
	})

	it('reads the form that takes a standing rule away', () => {
		const changes = [
			modeChangeOf(form({ intent: 'remove-rule', id: 'rule-1' })),
			modeChangeOf(form({ intent: 'remove-rule', id: '' })),
		]

		expect(changes).toEqual([
			{ ok: true, value: { op: 'remove_rule', id: 'rule-1' } },
			{ ok: false, message: 'Pick a rule to take away.' },
		])
	})

	it('reads the switch forms into the changes the engine takes', () => {
		const changes = [
			modeChangeOf(form({ intent: 'mode', mode: 'assist' })),
			modeChangeOf(form({ intent: 'mode', mode: 'auto' })),
			modeChangeOf(form({ intent: 'mode', mode: 'act' })),
			modeChangeOf(
				form({ intent: 'playbook-mode', service: 'core', playbook: 'x', mode: 'assist' }),
			),
			modeChangeOf(form({ intent: 'playbook-mode', service: 'core', playbook: 'x', mode: 'off' })),
			modeChangeOf(form({ intent: 'playbook-mode', service: 'core', mode: 'inherit' })),
			modeChangeOf(form({ intent: 'playbook-mode', service: 'core', mode: 'loud' })),
			modeChangeOf(form({ intent: 'engage', reason: '  disks look wrong ' })),
			modeChangeOf(form({ intent: 'engage', reason: ' ' })),
			modeChangeOf(form({ intent: 'clear' })),
			modeChangeOf(form({ intent: 'delete' })),
		]

		expect(changes).toEqual([
			{ ok: true, value: { op: 'set_mode', mode: 'assist' } },
			{ ok: true, value: { op: 'set_mode', mode: 'auto' } },
			{ ok: false, message: 'Pick a mode.' },
			{
				ok: true,
				value: { op: 'set_playbook_mode', service: 'core', playbook: 'x', mode: 'assist' },
			},
			{ ok: true, value: { op: 'set_playbook_mode', service: 'core', playbook: 'x', mode: 'off' } },
			{ ok: true, value: { op: 'set_playbook_mode', service: 'core', playbook: null, mode: null } },
			{ ok: false, message: 'Pick a mode.' },
			{ ok: true, value: { op: 'engage_safe_mode', reason: 'disks look wrong' } },
			{ ok: false, message: 'Say why safe mode is engaged.' },
			{ ok: true, value: { op: 'clear_safe_mode' } },
			{ ok: false, message: 'That form asks for nothing octarr knows.' },
		])
	})

	it('reads an answer, its rule and its confirmation, and nothing it does not know', () => {
		const answers = [
			decisionAnswerOf(
				form({ id: 'd1', choice: 'approve', remember: 'always', confirmed: 'true' }),
			),
			decisionAnswerOf(form({ id: 'd1', choice: 'deny', remember: 'sometimes' })),
			decisionAnswerOf(form({ id: 'd1' })),
		]

		expect(answers).toEqual([
			{
				ok: true,
				value: { id: 'd1', answer: { choice: 'approve', remember: 'always', confirmed: true } },
			},
			{
				ok: true,
				value: { id: 'd1', answer: { choice: 'deny', remember: null, confirmed: false } },
			},
			{ ok: false, message: 'Pick an answer.' },
		])
	})

	it('words an outcome with what the engine added', () => {
		const base = { actionId: null, decisionId: null, guard: null }

		const words = [
			outcomeMessage({ ...base, result: 'shadow', message: null }),
			outcomeMessage({ ...base, result: 'blocked', message: 'Safe mode is engaged.' }),
			outcomeMessage({ ...base, result: 'escalated', message: null }),
		]

		expect(words).toEqual([
			'Recorded in shadow: octarr is observing and sent nothing.',
			'Blocked before anything was sent. Safe mode is engaged.',
			'octarr can’t do this itself: you were told, and nothing was sent.',
		])
	})

	it('offers no rule that would stand in for the owner or for a confirmation', () => {
		const safe = {
			id: 'approve',
			label: 'Approve',
			executes: true,
			destructive: false,
			inPerson: false,
		}

		const destroys = { ...safe, destructive: true }
		const inPerson = { ...safe, inPerson: true }

		const offers = [
			ruleOffer({ class: 'a1', choices: [safe] }, true),
			ruleOffer({ class: 'a2', choices: [destroys] }, true),
			ruleOffer({ class: 'a2', choices: [inPerson] }, true),
			ruleOffer({ class: 'a3', choices: [safe] }, true),
			ruleOffer({ class: 'a3', choices: [safe] }, false),
			ruleOffer({ class: 'esc', choices: [] }, false),
		]

		expect(offers).toEqual(['always', null, null, null, 'never', null])
	})

	it('tells a post that wants JSON from a plain form', () => {
		const json = new Request('http://x/', { headers: { Accept: 'application/json' } })
		const page = new Request('http://x/', { headers: { Accept: 'text/html' } })

		expect([wantsJson(json), wantsJson(page)]).toEqual([true, false])
	})

	it('says a size in the unit that fits it', () => {
		expect([size(null), size(512), size(1536), size(5 * 1024 ** 3)]).toEqual([
			'size unknown',
			'512 B',
			'1.5 KB',
			'5.0 GB',
		])
	})
})
