import type { ActionSettings } from '../../api/core-action-settings'
import type { ActionView, LedgerAnswer, Outcome, ProposeAnswer } from '../../api/core-actions'
import type { AppsAnswer } from '../../api/core-apps'
import type { ConfigAnswer } from '../../api/core-config'
import type { AnswerOutcome, DecisionsAnswer, OneTapAnswer } from '../../api/core-decisions'
import type { HomeAnswer } from '../../api/core-home'
import type {
	DiscoverAnswer,
	SaveAnswer,
	SavedAnswer,
	TrialAnswer,
} from '../../api/core-saved-apps'
import type { ServicesAnswer } from '../../api/core-services'
import type { EngineSettings, Fetch } from '../engine'
import {
	type Answer,
	createTransport,
	engineTransport,
	type Transport,
	withQuery,
} from './transport'
import type { DecisionAnswer, ModeChange, ProposalItem } from './writes'

export type { Answer, Transport } from './transport'

export { createTransport, engineTransport, UNREADABLE, withQuery } from './transport'

export type { DecisionAnswer, ModeChange, ProposalItem } from './writes'

/** An app as the Apps page's form sends it. `secret` goes to the engine and nowhere else. */
export interface SavedAppForm {
	kind: string
	name: string
	url: string
	username: string
	secret: string
	/** Keep the credential the app is saved with, when none was typed. */
	keep: boolean
	/** The form changes the saved app of this name. Without it a save only adds. */
	replace: boolean
}

/**
 * The head's part of the engine's API (`/api/v1/core/…` and `/internal/core/…`), as the host
 * shell and shared layout read it. Feature apps build their own typed clients over `Transport`.
 */
export interface EngineApi {
	/** The services, on or off and why, and the entries of the main navigation. */
	services: (request: Request) => Promise<Answer<ServicesAnswer>>
	/** Each service's card on Home, and the apps' health in a few numbers. */
	home: (request: Request) => Promise<Answer<HomeAnswer>>
	/** Every configured app with its health, and what a service needs that is missing. */
	apps: (request: Request) => Promise<Answer<AppsAnswer>>
	/** The configuration that runs, and the last version that was turned down. */
	config: (request: Request) => Promise<Answer<ConfigAnswer>>
	/** The apps saved on the Apps page and what a form for each kind asks. An admin's. */
	savedApps: (request: Request) => Promise<Answer<SavedAnswer>>
	/** Saves an app, in place of the saved one of its name, and runs the configuration with it. */
	saveApp: (request: Request, app: SavedAppForm) => Promise<Answer<SaveAnswer>>
	/** Asks an app for its version once, with what a form holds, and saves nothing. */
	tryApp: (request: Request, app: SavedAppForm) => Promise<Answer<TrialAnswer>>
	/** Forgets a saved app. */
	removeApp: (request: Request, name: string) => Promise<Answer<SaveAnswer>>
	/** Looks for apps where they usually are, on the known hosts and on `host` when given. */
	discoverApps: (request: Request, host: string | null) => Promise<Answer<DiscoverAnswer>>
	/** The ledger, newest first, filtered by the query the page was asked with, and the switches. */
	ledger: (request: Request, filter: URLSearchParams) => Promise<Answer<LedgerAnswer>>
	/** One action of the ledger, wherever it is in it. */
	action: (request: Request, id: string) => Promise<Answer<ActionView>>
	/** The decision inbox: what waits for an answer, and what was answered. */
	decisions: (request: Request) => Promise<Answer<DecisionsAnswer>>
	/** What a one-tap link would answer, without answering. */
	oneTap: (request: Request, token: string) => Promise<Answer<OneTapAnswer>>
	actionSettings: (request: Request) => Promise<Answer<ActionSettings>>
	/** Changes the mode, a playbook's mode or the safe-mode latch. */
	changeMode: (request: Request, change: ModeChange) => Promise<Answer<ActionSettings>>
	/** Undoes an action, through the same guards it ran through; `confirmed` for one that destroys. */
	undo: (request: Request, id: string, confirmed: boolean) => Promise<Answer<Outcome>>
	/** Answers a decision from the page. */
	answer: (request: Request, id: string, answer: DecisionAnswer) => Promise<Answer<AnswerOutcome>>
	/** Answers a decision with what a one-tap link names. */
	answerOneTap: (request: Request, token: string) => Promise<Answer<AnswerOutcome>>
	/** Proposes one action of `service` per item, each through every guard of the kernel. */
	propose: (
		request: Request,
		service: string,
		items: ProposalItem[],
	) => Promise<Answer<ProposeAnswer>>
}

export function engineApiOf({ get, post }: Transport): EngineApi {
	return {
		services: async (request) => get(request, 'core/services'),
		home: async (request) => get(request, 'core/home'),
		apps: async (request) => get(request, 'core/apps'),
		config: async (request) => get(request, 'core/config'),
		savedApps: async (request) => get(request, 'core/apps/saved'),
		saveApp: async (request, app) => post(request, 'core/apps/saved', JSON.stringify(app)),
		tryApp: async (request, app) => post(request, 'core/apps/saved/try', JSON.stringify(app)),
		removeApp: async (request, name) =>
			post(request, 'core/apps/saved/remove', JSON.stringify({ name })),
		discoverApps: async (request, host) =>
			post(request, 'core/apps/discover', JSON.stringify({ host })),
		ledger: async (request, filter) => get(request, withQuery('core/actions', filter)),
		action: async (request, id) => get(request, `core/actions/${encodeURIComponent(id)}`),
		decisions: async (request) => get(request, 'core/decisions'),
		oneTap: async (request, token) =>
			get(request, `core/decisions/one-tap?${new URLSearchParams({ token })}`),
		actionSettings: async (request) => get(request, 'core/actions/mode'),
		changeMode: async (request, change) =>
			post(request, 'core/actions/mode', JSON.stringify(change)),
		undo: async (request, id, confirmed) =>
			post(request, `core/actions/${encodeURIComponent(id)}/undo`, JSON.stringify({ confirmed })),
		answer: async (request, id, answer) =>
			post(request, `core/decisions/${encodeURIComponent(id)}/answer`, JSON.stringify(answer)),
		answerOneTap: async (request, token) =>
			post(request, 'core/decisions/one-tap', JSON.stringify({ token })),
		propose: async (request, service, items) =>
			post(request, 'core/actions', JSON.stringify({ service, items })),
	}
}

export function createEngineApi(settings: EngineSettings, send: Fetch = fetch): EngineApi {
	return engineApiOf(createTransport(settings, send))
}

let api: EngineApi | undefined

/** The head API of the engine that started this process. */
export function engineApi(): EngineApi {
	api ??= engineApiOf(engineTransport())

	return api
}
