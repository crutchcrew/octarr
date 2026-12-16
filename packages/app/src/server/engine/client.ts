import * as v from 'valibot'

import {
	ENGINE_HEADER,
	type EngineSettings,
	engineSettings,
	type Failure,
	type Fetch,
	RELAYED,
	UNREACHABLE,
} from '#/server/engine'

import type { ActionSettings } from './api/core-action-settings'
import type { ActionView, LedgerAnswer, Outcome, ProposeAnswer } from './api/core-actions'
import type { AppsAnswer } from './api/core-apps'
import type { ConfigAnswer } from './api/core-config'
import type { AnswerOutcome, DecisionsAnswer, OneTapAnswer } from './api/core-decisions'
import type { HomeAnswer } from './api/core-home'
import type { ServicesAnswer } from './api/core-services'
import type { DownloadsStatus } from './api/downloads-status'
import type { TransferAnswer } from './api/downloads-transfer'
import type { TransfersAnswer } from './api/downloads-transfers'
import type { CompletenessAnswer } from './api/healer-completeness'
import type { ExplainAnswer } from './api/healer-explain'
import type { IncidentDetail, IncidentsAnswer } from './api/healer-incidents'
import type { LibraryAnswer } from './api/healer-library'
import type { MappingAnswer, MappingView } from './api/healer-mapping'
import type { OverviewAnswer } from './api/healer-overview'
import type { QueueAnswer } from './api/healer-queue'
import type { HealerStatus } from './api/healer-status'
import type { DecisionAnswer, MappingSubmission, ModeChange, ProposalItem, Written } from './writes'

export type { DecisionAnswer, MappingSubmission, ModeChange, ProposalItem } from './writes'

/** An answer of the engine's API, or why there is none. */
export type Answer<T> = { ok: true; data: T } | Failure

/** Said when the engine answered with something that is not JSON. */
export const UNREADABLE: Failure = {
	ok: false,
	status: 502,
	message: "octarr's engine answered in a way this page can't read. Reload to try again.",
}

/** A write, and the headers it goes with beside the engine's own. */
interface Sending {
	body: Written
	headers?: Record<string, string>
}

/** What every refusal of the API carries, whatever else it says. */
const Refusal = v.object({ message: v.string() })

/**
 * The engine's API (`/api/v1/…`), as the pages read it. The answers' types are generated from
 * the engine's own structs (`bun run types`), so they are not checked a second time here: an
 * answer that is not JSON, or a status other than 200, is a failure the page shows instead.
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
	healerStatus: (request: Request) => Promise<Answer<HealerStatus>>
	/** What the healer's last pass found: its numbers, the open incidents, the apps it read. */
	healerOverview: (request: Request) => Promise<Answer<OverviewAnswer>>
	/** Every series with its seasons, and every movie, as the last pass left them. */
	healerLibrary: (request: Request) => Promise<Answer<LibraryAnswer>>
	/** Every queue row with the transfer it is joined to, or why it has none. */
	healerQueue: (request: Request) => Promise<Answer<QueueAnswer>>
	/** The incidents on record that match the page's filters, and what each would get done. */
	healerIncidents: (request: Request, filter: URLSearchParams) => Promise<Answer<IncidentsAnswer>>
	/** One incident with its evidence, its items and what octarr would do about it. */
	healerIncident: (request: Request, key: string) => Promise<Answer<IncidentDetail>>
	/** Why the items the query names are where they are. */
	healerExplain: (request: Request, query: URLSearchParams) => Promise<Answer<ExplainAnswer>>
	/** Each season of the shows the query names, with what has aired and what has a file. */
	healerCompleteness: (
		request: Request,
		query: URLSearchParams,
	) => Promise<Answer<CompletenessAnswer>>
	downloadsStatus: (request: Request) => Promise<Answer<DownloadsStatus>>
	/** One page of every download client's transfers, and every client's panel. */
	downloadsTransfers: (request: Request, query: URLSearchParams) => Promise<Answer<TransfersAnswer>>
	/** One transfer of one client, with its files, trackers and peers. */
	downloadsTransfer: (
		request: Request,
		client: string,
		id: string,
	) => Promise<Answer<TransferAnswer>>
	/** The ledger, newest first, filtered by the query the page was asked with, and the switches. */
	ledger: (request: Request, filter: URLSearchParams) => Promise<Answer<LedgerAnswer>>
	/** One action of the ledger, wherever it is in it. */
	action: (request: Request, id: string) => Promise<Answer<ActionView>>
	/** The decision inbox: what waits for an answer, and what was answered. */
	decisions: (request: Request) => Promise<Answer<DecisionsAnswer>>
	/** What a one-tap link would answer, without answering. */
	oneTap: (request: Request, token: string) => Promise<Answer<OneTapAnswer>>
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
	/** One review of how a download's files map to episodes. */
	mapping: (request: Request, id: string) => Promise<Answer<MappingView>>
	/** The review whose import a decision of the inbox runs. */
	mappingOfDecision: (request: Request, decision: string) => Promise<Answer<MappingView>>
	/** Takes a mapping, checked against the arr as it is now; answers its problems otherwise. */
	submitMapping: (
		request: Request,
		id: string,
		submission: MappingSubmission,
	) => Promise<Answer<MappingAnswer>>
}

/** `path` with `query` after it, or alone when the query is empty. */
function withQuery(path: string, query: URLSearchParams): string {
	const search = query.toString()

	return search === '' ? path : `${path}?${search}`
}

export function createEngineApi(settings: EngineSettings, send: Fetch = fetch): EngineApi {
	/**
	 * Reads go to the API under `/api/v1/`; writes go to the same handlers under `/internal/`,
	 * which only this process reaches, as the signed-in reader whose cookie it relays.
	 */
	async function call<T>(request: Request, path: string, sending?: Sending): Promise<Answer<T>> {
		const written = sending?.body
		const headers = new Headers({ ...sending?.headers, [ENGINE_HEADER]: settings.secret })

		if (written !== undefined) {
			headers.set('Content-Type', 'application/json')
		}

		for (const name of RELAYED) {
			const value = request.headers.get(name)

			if (value !== null) {
				headers.set(name, value)
			}
		}

		let response: Response

		try {
			response = await send(
				`${settings.url}${path}`,
				written === undefined
					? { method: 'GET', headers }
					: { method: 'POST', headers, body: JSON.stringify(written) },
			)
		} catch {
			// The engine is this process's parent: it is restarting, or shutting both down
			return UNREACHABLE
		}

		let sent: unknown

		try {
			sent = JSON.parse(await response.text())
		} catch {
			return { ...UNREADABLE, status: response.ok ? UNREADABLE.status : response.status }
		}

		if (!response.ok) {
			const refused = v.safeParse(Refusal, sent)

			return {
				ok: false,
				status: response.status,
				message: refused.success ? refused.output.message : UNREACHABLE.message,
			}
		}

		// The answer's type is generated from the very struct the engine serialized it from, and CI
		// fails when the two drift, so a second schema here would only restate it
		// SAFETY: `T` is the generated type of the route at `path`, and the status was 200
		// oxlint-disable-next-line typescript/no-unsafe-type-assertion -- The type is the engine's own, see above
		return { ok: true, data: sent as T }
	}

	async function get<T>(request: Request, path: string): Promise<Answer<T>> {
		return call(request, `/api/v1/${path}`)
	}

	async function post<T>(request: Request, path: string, body: Written): Promise<Answer<T>> {
		return call(request, `/internal/${path}`, { body })
	}

	return {
		services: async (request) => get(request, 'core/services'),
		home: async (request) => get(request, 'core/home'),
		apps: async (request) => get(request, 'core/apps'),
		config: async (request) => get(request, 'core/config'),
		healerStatus: async (request) => get(request, 'healer/status'),
		healerOverview: async (request) => get(request, 'healer/overview'),
		healerLibrary: async (request) => get(request, 'healer/library'),
		healerQueue: async (request) => get(request, 'healer/queue'),
		healerIncidents: async (request, filter) => get(request, withQuery('healer/incidents', filter)),
		healerIncident: async (request, key) =>
			get(request, `healer/incidents/${encodeURIComponent(key)}`),
		healerExplain: async (request, query) => get(request, withQuery('healer/explain', query)),
		healerCompleteness: async (request, query) =>
			get(request, withQuery('healer/completeness', query)),
		downloadsStatus: async (request) => get(request, 'downloads/status'),
		downloadsTransfers: async (request, query) => {
			const search = query.toString()

			return get(request, search === '' ? 'downloads/transfers' : `downloads/transfers?${search}`)
		},
		downloadsTransfer: async (request, client, id) =>
			get(request, `downloads/transfers/${encodeURIComponent(client)}/${encodeURIComponent(id)}`),
		ledger: async (request, filter) => {
			const query = filter.toString()

			return get(request, query === '' ? 'core/actions' : `core/actions?${query}`)
		},
		action: async (request, id) => get(request, `core/actions/${encodeURIComponent(id)}`),
		decisions: async (request) => get(request, 'core/decisions'),
		oneTap: async (request, token) =>
			get(request, `core/decisions/one-tap?${new URLSearchParams({ token })}`),
		changeMode: async (request, change) => post(request, 'core/actions/mode', change),
		undo: async (request, id, confirmed) =>
			post(request, `core/actions/${encodeURIComponent(id)}/undo`, { confirmed }),
		answer: async (request, id, answer) =>
			post(request, `core/decisions/${encodeURIComponent(id)}/answer`, answer),
		answerOneTap: async (request, token) => post(request, 'core/decisions/one-tap', { token }),
		propose: async (request, service, items) => post(request, 'core/actions', { service, items }),
		mapping: async (request, id) => get(request, `healer/mapping/${encodeURIComponent(id)}`),
		mappingOfDecision: async (request, decision) =>
			get(request, `healer/mapping/by-decision/${encodeURIComponent(decision)}`),
		// A service's writes are under `/api/v1/` alone. The visitor's post passed the engine's
		// origin check on its way to this page, so the page says the write is its own
		submitMapping: async (request, id, submission) =>
			call(request, `/api/v1/healer/mapping/${encodeURIComponent(id)}`, {
				body: submission,
				headers: { 'Sec-Fetch-Site': 'same-origin' },
			}),
	}
}

let api: EngineApi | undefined

/** The API of the engine that started this process. */
export function engineApi(): EngineApi {
	api ??= createEngineApi(engineSettings())

	return api
}
