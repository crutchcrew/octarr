import type { CompletenessAnswer } from './api/healer-completeness'
import type { ExplainAnswer } from './api/healer-explain'
import type { IncidentDetail, IncidentsAnswer } from './api/healer-incidents'
import type { LibraryAnswer } from './api/healer-library'
import type { MappingAnswer, MappingView } from './api/healer-mapping'
import type { MergesAnswer, SpaceAnswer, TimelineAnswer } from './api/healer-outcomes'
import type { OverviewAnswer } from './api/healer-overview'
import type { QueueAnswer } from './api/healer-queue'
import type { AliasesView, AskAnswer, ReleasesView } from './api/healer-releases'
import type {
	ChangesView,
	ClientsView,
	DesiredView,
	RestoreAnswer,
	RuntimeView,
} from './api/healer-runtime'
import type { HealerStatus } from './api/healer-status'
import type { Answer } from './client'
import type { AliasAsk, ClientControl, MappingSubmission, Sending, Written } from './writes'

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
	/** Asks for a check of the apps now rather than at the next turn. */
	healerCheck: (request: Request) => Promise<Answer<AskAnswer>>
	/** Each download client beside what octarr wants of it. */
	healerClients: (request: Request) => Promise<Answer<ClientsView>>
	/** Proposes one control of a download client's panel. */
	healerClientControl: (
		request: Request,
		client: string,
		control: ClientControl,
	) => Promise<Answer<RestoreAnswer>>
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

/** How the healer's calls reach the engine: the transport of the engine's API. */
export interface Transport {
	/** A read under `/api/v1/`. */
	get: <T>(request: Request, path: string) => Promise<Answer<T>>
	/** A write under `/internal/`. */
	post: <T>(request: Request, path: string, body: Written) => Promise<Answer<T>>
	/** A call to `path` as it is, with what it sends. */
	call: <T>(request: Request, path: string, sending?: Sending) => Promise<Answer<T>>
}

/** `path` with `query` after it, or alone when the query is empty. */
function withQuery(path: string, query: URLSearchParams): string {
	const search = query.toString()

	return search === '' ? path : `${path}?${search}`
}

/** The healer's calls, over `transport`. */
export function healerApi({ get, post, call }: Transport): HealerApi {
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
			post(request, `healer/changes/${encodeURIComponent(`${id}`)}/restore`, {}),
		healerCheck: async (request) => post(request, 'healer/runtime/check', {}),
		healerClients: async (request) => get(request, 'healer/clients'),
		healerClientControl: async (request, client, control) =>
			post(request, `healer/clients/${encodeURIComponent(client)}/control`, control),
		healerAliases: async (request) => get(request, 'healer/aliases'),
		addAlias: async (request, alias) => post(request, 'healer/aliases', alias),
		removeAlias: async (request, alias) => post(request, 'healer/aliases/remove', alias),
		healerReleases: async (request) => get(request, 'healer/releases'),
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
