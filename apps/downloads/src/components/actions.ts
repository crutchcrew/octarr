/**
 * What the buttons of a transfer's page ask the action kernel for. Each one is one action of the
 * downloads service, aimed at the one transfer of the one client the page shows: there is no form
 * here that names a list, a pattern or every transfer. The engine decides each one; this only
 * reads the form and words what it answered.
 */
import type { Outcome } from '@octarr/core/api/core-actions'
import { field } from '@octarr/core/lib/form'
import { outcomeMessage, type Read } from '@octarr/core/server/actions'
import type {
	Answer,
	DecisionAnswer,
	EngineApi,
	ProposalItem,
} from '@octarr/core/server/engine/client'

/** The service the actions belong to. */
export const SERVICE = 'downloads'

/** The playbooks a transfer's page offers, by the names the engine registers them under. */
export const PLAYBOOKS = [
	'pause',
	'resume',
	'reorder',
	'force-start',
	'recheck',
	'set-category',
	'remove-with-data',
	'remove-keeping-data',
] as const

export type TransferPlaybook = (typeof PLAYBOOKS)[number]

/** What each does, as the ledger reads it. */
export const DOING: Record<TransferPlaybook, string> = {
	pause: 'Pause',
	resume: 'Resume',
	recheck: 'Check the data again of',
	reorder: 'Move in the queue',
	'force-start': 'Start past the queue',
	'set-category': 'Change the category of',
	'remove-keeping-data': 'Remove, keeping its data,',
	'remove-with-data': 'Remove and delete the data of',
}

/** Where a reorder moves a transfer. */
export type Move = 'top' | 'up' | 'down' | 'bottom'

/** The moves, in the order the buttons show them, with their words. */
export const MOVES: readonly { to: Move; label: string }[] = [
	{ to: 'top', label: 'To the top' },
	{ to: 'up', label: 'Up one' },
	{ to: 'down', label: 'Down one' },
	{ to: 'bottom', label: 'To the bottom' },
]

/** What the handler of a transfer's playbook is given beside the transfer. */
export interface TransferParams {
	/** The client, as the configuration names it. */
	client: string
	to?: Move
	/** The place in the queue the page showed the transfer at, which a move up or down names. */
	from?: number
	forced?: boolean
	category?: string
}

function playbookOf(value: string): TransferPlaybook | undefined {
	return PLAYBOOKS.find((playbook) => playbook === value)
}

function moveOf(value: string): Move | undefined {
	return MOVES.find((move) => move.to === value)?.to
}

/** The params of `playbook` from its form, or why they don't fit. */
function paramsOf(
	playbook: TransferPlaybook,
	form: FormData,
	client: string,
): Read<TransferParams> {
	if (playbook === 'reorder') {
		const to = moveOf(field(form, 'to'))
		const place = field(form, 'from')
		const from = place === '' ? Number.NaN : Number(place)

		if (to === undefined) {
			return { ok: false, message: 'Pick where in the queue to move it.' }
		}

		// The engine reads a move up or down back against the place it was made from
		return Number.isSafeInteger(from) && from >= 0
			? { ok: true, value: { client, to, from } }
			: { ok: true, value: { client, to } }
	}

	if (playbook === 'force-start') {
		return { ok: true, value: { client, forced: field(form, 'forced') !== 'false' } }
	}

	if (playbook === 'set-category') {
		return { ok: true, value: { client, category: field(form, 'category').trim() } }
	}

	return { ok: true, value: { client } }
}

/** The one action a transfer page's form asks for, or why it asks for none. */
export function transferActionOf(
	form: FormData,
	client: string,
	id: string,
): Read<{ item: ProposalItem; destructive: boolean; confirmed: boolean }> {
	const playbook = playbookOf(field(form, 'playbook'))

	if (playbook === undefined) {
		return { ok: false, message: 'That form asks for nothing octarr can do to a transfer.' }
	}

	const params = paramsOf(playbook, form, client)

	if (!params.ok) {
		return params
	}

	return {
		ok: true,
		value: {
			item: {
				playbook,
				target: { kind: 'download', id },
				description: `${DOING[playbook]} the transfer ${id} of ${client}`,
				params: params.value,
			},
			destructive: playbook === 'remove-with-data',
			confirmed: field(form, 'confirmed') === 'true',
		},
	}
}

/** What of the engine's API an action of a page takes: a proposal, and an answer to it. */
export interface ActionApi {
	propose: EngineApi['propose']
	answer: (
		request: Request,
		id: string,
		answer: DecisionAnswer,
	) => Promise<Answer<{ outcome: Outcome | null }>>
}

/** What became of an action a page asked for, and whether it was carried out. */
export interface Done {
	outcome: Outcome
	/** It ran, or the client already was as it would have made it. */
	done: boolean
	message: string
}

function settled(outcome: Outcome): Done {
	return {
		outcome,
		done: outcome.result === 'succeeded' || outcome.result === 'already_done',
		message: outcomeMessage(outcome),
	}
}

/**
 * Proposes one action as the reader signed in, and when the kernel asks for their decision, gives
 * it: an admin who pressed the button on this page is the owner answering in person. What deletes
 * data is answered `confirmed` only when the reader confirmed it; otherwise the engine refuses
 * the answer and nothing is sent.
 */
export async function runTransferAction(
	api: ActionApi,
	request: Request,
	asked: { item: ProposalItem; confirmed: boolean },
): Promise<Answer<Done>> {
	const { item, confirmed } = asked
	const proposed = await api.propose(request, SERVICE, [item])

	if (!proposed.ok) {
		return proposed
	}

	const outcome = proposed.data.outcomes.at(0)

	if (outcome === undefined) {
		return { ok: false, status: 502, message: 'The engine said nothing about the action.' }
	}

	if (outcome.result !== 'needs_decision' || outcome.decisionId === null) {
		return { ok: true, data: settled(outcome) }
	}

	const answered = await api.answer(request, outcome.decisionId, {
		choice: 'approve',
		remember: null,
		confirmed,
	})

	if (!answered.ok) {
		return answered
	}

	return { ok: true, data: settled(answered.data.outcome ?? outcome) }
}
