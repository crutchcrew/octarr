/**
 * What the Ledger and Decisions pages say about the action kernel, and how they read their forms.
 * Every decision about an action is the engine's; this only words what it answered.
 */
import * as v from 'valibot'

import { field } from '#/lib/form'

import type {
	ActionView,
	Class,
	Mode,
	Outcome,
	OutcomeKind,
	PlaybookMode,
	Status,
} from './engine/api/core-actions'
import type { DecisionView } from './engine/api/core-decisions'
import type { DecisionAnswer, EngineApi, ModeChange } from './engine/client'

type Tone = 'neutral' | 'accent' | 'success' | 'warning' | 'destructive' | 'info'

export const CLASS_LABEL: Record<Class, string> = {
	a0: 'A0 · reports',
	a1: 'A1 · reversible',
	a2: 'A2 · bounded',
	a3: 'A3 · owner decides',
	esc: 'Escalation',
}

/** The global modes, from the one that does least. */
export const MODES: Mode[] = ['observe', 'assist', 'auto']

export const MODE_LABEL: Record<Mode, string> = {
	observe: 'Observe',
	assist: 'Assist',
	auto: 'Auto',
}

export const MODE_WORDS: Record<Mode, string> = {
	observe: 'Observing: every action is recorded below as a shadow, and nothing is sent.',
	assist: 'Assisting: reversible A1 actions run; A2 and A3 wait for your decision.',
	auto: 'Automatic: A1 and A2 actions that pass every guard run; A3 waits for your decision.',
}

export const STATUS_LABEL: Record<Status, string> = {
	shadow: 'Shadow',
	pending: 'Pending',
	executing: 'Running',
	succeeded: 'Done',
	failed: 'Failed',
	blocked: 'Blocked',
	undone: 'Undone',
	needs_reverify: 'Checking',
}

export const STATUS_TONE: Record<Status, Tone> = {
	shadow: 'info',
	pending: 'neutral',
	executing: 'accent',
	succeeded: 'success',
	failed: 'destructive',
	blocked: 'warning',
	undone: 'neutral',
	needs_reverify: 'warning',
}

const OUTCOME_WORDS: Record<OutcomeKind, string> = {
	shadow: 'Recorded in shadow: octarr is observing and sent nothing.',
	blocked: 'Blocked before anything was sent.',
	needs_decision: 'It waits for your decision.',
	already_done: 'It was already done: nothing was sent.',
	succeeded: 'Done, and read back from the app.',
	failed: 'It failed.',
	unverified: 'Sent, but not read back yet: octarr checks again shortly.',
	escalated: 'octarr can’t do this itself: you were told, and nothing was sent.',
	refused: 'Refused.',
}

/** What became of an action, in a sentence, with the engine's own words when it has some. */
export function outcomeMessage(outcome: Outcome): string {
	const words = OUTCOME_WORDS[outcome.result]

	return outcome.message === null || outcome.message === '' ? words : `${words} ${outcome.message}`
}

/** Who did something, as the ledger shows it. */
export function actorLabel(actor: { kind: string; id: string | null }, playbook = ''): string {
	switch (actor.kind) {
		case 'playbook': {
			return playbook === '' ? 'A playbook' : `Playbook ${playbook}`
		}

		case 'token': {
			return `API token ${actor.id ?? ''}`.trim()
		}

		default: {
			return 'A person, signed in'
		}
	}
}

/** Whether the reader may change back an action from the page: the engine still checks. */
export function canUndo(action: ActionView, admin: boolean): boolean {
	return admin && action.undoable
}

/** What a form asked for, or the words for one that asks for nothing octarr has. */
export type Read<T> = { ok: true; value: T } | { ok: false; message: string }

function refused<T>(message: string): Read<T> {
	return { ok: false, message }
}

function read<T>(value: T): Read<T> {
	return { ok: true, value }
}

const GlobalMode = v.picklist(['observe', 'assist', 'auto'])

const OwnMode = v.picklist(['off', 'observe', 'assist', 'auto'])

function playbookMode(value: string): PlaybookMode | null | undefined {
	if (value === '' || value === 'inherit') {
		return null
	}

	const mode = v.safeParse(OwnMode, value)

	return mode.success ? mode.output : undefined
}

/** The change a switch form asks for, or the words for one that asks for nothing octarr has. */
export function modeChangeOf(form: FormData): Read<ModeChange> {
	switch (field(form, 'intent')) {
		case 'mode': {
			const mode = v.safeParse(GlobalMode, field(form, 'mode'))

			return mode.success ? read({ op: 'set_mode', mode: mode.output }) : refused('Pick a mode.')
		}

		case 'playbook-mode': {
			const service = field(form, 'service')
			const mode = playbookMode(field(form, 'mode'))

			if (service === '' || mode === undefined) {
				return refused('Pick a mode.')
			}

			const playbook = field(form, 'playbook')

			return read({
				op: 'set_playbook_mode',
				service,
				playbook: playbook === '' ? null : playbook,
				mode,
			})
		}

		case 'engage': {
			const reason = field(form, 'reason').trim()

			return reason === ''
				? refused('Say why safe mode is engaged.')
				: read({ op: 'engage_safe_mode', reason })
		}

		case 'clear': {
			return read({ op: 'clear_safe_mode' })
		}

		case 'remove-rule': {
			const id = field(form, 'id')

			return id === '' ? refused('Pick a rule to take away.') : read({ op: 'remove_rule', id })
		}

		default: {
			return refused('That form asks for nothing octarr knows.')
		}
	}
}

/** The decision a form answers and how, or the words for a form that answers nothing. */
export function decisionAnswerOf(form: FormData): Read<{ id: string; answer: DecisionAnswer }> {
	const id = field(form, 'id')
	const choice = field(form, 'choice')

	if (id === '' || choice === '') {
		return refused('Pick an answer.')
	}

	const remember = field(form, 'remember')

	return read({
		id,
		answer: {
			choice,
			remember: remember === 'always' || remember === 'never' ? remember : null,
			confirmed: field(form, 'confirmed') === 'true',
		},
	})
}

/**
 * The standing rule an answer may also be kept as, or none. The engine refuses the rest: no rule
 * about an escalation, and no Always for what only the owner runs (A3), what is confirmed first
 * or what is approved in person, since a rule must never stand in for any of them.
 */
export function ruleOffer(
	decision: Pick<DecisionView, 'class' | 'choices'>,
	executes: boolean,
): 'always' | 'never' | null {
	if (decision.class === 'esc') {
		return null
	}

	if (!executes) {
		return 'never'
	}

	const confirmed = decision.choices.some((choice) => choice.destructive || choice.inPerson)

	return decision.class === 'a3' || confirmed ? null : 'always'
}

/** Whether a post came from `<oc-confirm-action>`, which reads a JSON answer instead of a page. */
export function wantsJson(request: Request): boolean {
	return request.headers.get('Accept')?.includes('application/json') === true
}

/** Bytes in the largest unit that keeps a number above one. */
export function size(bytes: number | null): string {
	if (bytes === null) {
		return 'size unknown'
	}

	const units = ['B', 'KB', 'MB', 'GB', 'TB']

	let value = bytes

	let unit = 0

	while (value >= 1024 && unit < units.length - 1) {
		value /= 1024
		unit += 1
	}

	return `${unit === 0 ? value : value.toFixed(1)} ${units[unit]}`
}

/** Who engaged or cleared safe mode, from the engine's `user:<id>`, `token:<id>` or `kernel`. */
export function latchedBy(by: string | null): string {
	if (by === null || by === '') {
		return 'nobody yet'
	}

	if (by === 'kernel') {
		return 'octarr itself'
	}

	return by.startsWith('token:') ? `API token ${by.slice('token:'.length)}` : 'an admin'
}

/**
 * The action an undo posted without its confirmation is about, when changing it back destroys
 * something: the page asks before it is sent. Read by its id, wherever it is in the ledger; the
 * engine refuses it unconfirmed either way.
 */
export async function undoToConfirm(
	api: Pick<EngineApi, 'action'>,
	request: Request,
	form: FormData,
): Promise<ActionView | null> {
	if (field(form, 'intent') !== 'undo' || field(form, 'confirmed') === 'true') {
		return null
	}

	const id = field(form, 'id')

	if (id === '') {
		return null
	}

	const action = await api.action(request, id)

	return action.ok && action.data.undoDestroys ? action.data : null
}
