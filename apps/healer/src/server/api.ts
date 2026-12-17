import type { CompletenessAnswer } from '@octarr/core/api/healer-completeness'
import type { ExplainAnswer } from '@octarr/core/api/healer-explain'
import type { IncidentDetail, IncidentsAnswer } from '@octarr/core/api/healer-incidents'
import type { LibraryAnswer } from '@octarr/core/api/healer-library'
import type { MappingAnswer, MappingView } from '@octarr/core/api/healer-mapping'
import type { MergesAnswer, SpaceAnswer, TimelineAnswer } from '@octarr/core/api/healer-outcomes'
import type { OverviewAnswer } from '@octarr/core/api/healer-overview'
import type { Preferences, Waits } from '@octarr/core/api/healer-preferences'
import type { QueueAnswer } from '@octarr/core/api/healer-queue'
import type { AliasesView, AskAnswer, ReleasesView } from '@octarr/core/api/healer-releases'
import type {
	ChangesView,
	DesiredView,
	RestoreAnswer,
	RuntimeView,
} from '@octarr/core/api/healer-runtime'
import type { HealerStatus } from '@octarr/core/api/healer-status'
import {
	type Answer,
	engineTransport,
	type Transport,
	withQuery,
} from '@octarr/core/server/engine/transport'

/** A mapping of a review's files to episodes, as its page sends it. */
export interface MappingSubmission {
	/** The files the page was drawn from, so a mapping of files that changed is not taken. */
	fingerprint: string
	/** The target chosen for each file, by the file's id; `skip` leaves it out. */
	mapping: Record<string, string>
}

/** An alias of a series, as the aliases page adds or removes it. */
export interface AliasAsk {
	app: string
	seriesId: number
	title: string
}

/** What a search for one missing item became: the releases found, each waiting in Decisions. */
export interface SearchAnswer {
	/** One per release the search would grab. */
	items: { description: string }[]
	/** What the kernel made of each, in the same order. */
	outcomes?: { result: string; decisionId: string | null; message: string | null }[]
}

/** The healer's part of the engine's API, as the pages read it. */
export interface HealerApi {
	healerStatus: (request: Request) => Promise<Answer<HealerStatus>>
	/** What the healer's last pass found: its numbers, the open incidents, the apps it read. */
	healerOverview: (request: Request) => Promise<Answer<OverviewAnswer>>
	/** Every series with its seasons, and every movie, as the last pass left them. */
	healerLibrary: (request: Request) => Promise<Answer<LibraryAnswer>>
	/** Every queue row with the transfer it is joined to, or why it has none. */
	healerQueue: (request: Request) => Promise<Answer<QueueAnswer>>
	/** Each request of the request app, from asked for to playable, newest first. */
	healerTimeline: (request: Request) => Promise<Answer<TimelineAnswer>>
	/** The series folded into another upstream, and the migration prepared for each. */
	healerMerges: (request: Request) => Promise<Answer<MergesAnswer>>
	/** The transfers whose space could be given back, and those kept back. */
	healerSpace: (request: Request) => Promise<Answer<SpaceAnswer>>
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
	/** The desired-state document as last loaded: its hash, what it asserts, and the drift. */
	healerDesired: (request: Request) => Promise<Answer<DesiredView>>
	/** The reconcilers' incidents, each app's contract, and the apps nothing is written to. */
	healerRuntime: (request: Request) => Promise<Answer<RuntimeView>>
	/** What changed in the apps outside octarr, masked, with what a restore would write. */
	healerChanges: (request: Request) => Promise<Answer<ChangesView>>
	/** Proposes putting one outside change back. */
	healerRestore: (request: Request, id: number) => Promise<Answer<RestoreAnswer>>
	/** The waits before the healer calls something a problem, and what they are out of the box. */
	healerPreferences: (request: Request) => Promise<Answer<Preferences>>
	/** Sets the waits, each in minutes; the next pass judges by them. */
	saveWaits: (request: Request, waits: Waits) => Promise<Answer<Waits>>
	/** Asks for a pass over the libraries and the queues now rather than at the next turn. */
	healerRecheck: (request: Request) => Promise<Answer<{ requested: boolean }>>
	/** Searches for one missing item and leaves what it found in Decisions for approval. */
	searchItem: (request: Request, app: string, key: string) => Promise<Answer<SearchAnswer>>
	/** Asks for a check of the apps' settings now rather than at the next turn. */
	healerCheck: (request: Request) => Promise<Answer<AskAnswer>>
	/** The alias table, and the Sonarrs an alias can be added in. */
	healerAliases: (request: Request) => Promise<Answer<AliasesView>>
	addAlias: (request: Request, alias: AliasAsk) => Promise<Answer<AskAnswer>>
	removeAlias: (request: Request, alias: AliasAsk) => Promise<Answer<AskAnswer>>
	/** The dead ends, the profile advice, the stopgap ledger and the forced grabs. */
	healerReleases: (request: Request) => Promise<Answer<ReleasesView>>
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

/** The healer's calls, over `transport`. */
export function createHealerApi({ get, post, call }: Transport): HealerApi {
	return {
		healerStatus: async (request) => get(request, 'healer/status'),
		healerOverview: async (request) => get(request, 'healer/overview'),
		healerLibrary: async (request) => get(request, 'healer/library'),
		healerQueue: async (request) => get(request, 'healer/queue'),
		healerTimeline: async (request) => get(request, 'healer/timeline'),
		healerMerges: async (request) => get(request, 'healer/merges'),
		healerSpace: async (request) => get(request, 'healer/space'),
		healerIncidents: async (request, filter) => get(request, withQuery('healer/incidents', filter)),
		healerIncident: async (request, key) =>
			get(request, `healer/incidents/${encodeURIComponent(key)}`),
		healerExplain: async (request, query) => get(request, withQuery('healer/explain', query)),
		healerCompleteness: async (request, query) =>
			get(request, withQuery('healer/completeness', query)),
		healerDesired: async (request) => get(request, 'healer/desired'),
		healerRuntime: async (request) => get(request, 'healer/runtime'),
		healerChanges: async (request) => get(request, 'healer/changes'),
		healerRestore: async (request, id) =>
			post(request, `healer/changes/${encodeURIComponent(`${id}`)}/restore`, '{}'),
		healerPreferences: async (request) => get(request, 'healer/settings'),
		saveWaits: async (request, waits) => post(request, 'healer/settings', JSON.stringify(waits)),
		healerRecheck: async (request) => post(request, 'healer/recheck', '{}'),
		searchItem: async (request, app, key) =>
			post(request, 'healer/proposals/fill-item', JSON.stringify({ app, key })),
		healerCheck: async (request) => post(request, 'healer/runtime/check', '{}'),
		healerAliases: async (request) => get(request, 'healer/aliases'),
		addAlias: async (request, alias) => post(request, 'healer/aliases', JSON.stringify(alias)),
		removeAlias: async (request, alias) =>
			post(request, 'healer/aliases/remove', JSON.stringify(alias)),
		healerReleases: async (request) => get(request, 'healer/releases'),
		mapping: async (request, id) => get(request, `healer/mapping/${encodeURIComponent(id)}`),
		mappingOfDecision: async (request, decision) =>
			get(request, `healer/mapping/by-decision/${encodeURIComponent(decision)}`),
		// A service's writes are under `/api/v1/` alone. The visitor's post passed the engine's
		// origin check on its way to this page, so the page says the write is its own
		submitMapping: async (request, id, submission) =>
			call(request, `/api/v1/healer/mapping/${encodeURIComponent(id)}`, {
				body: JSON.stringify(submission),
				headers: { 'Sec-Fetch-Site': 'same-origin' },
			}),
	}
}

let api: HealerApi | undefined

/** The healer API of the engine that started this process. */
export function healerApi(): HealerApi {
	api ??= createHealerApi(engineTransport())

	return api
}
