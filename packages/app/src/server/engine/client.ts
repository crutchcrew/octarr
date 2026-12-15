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

import type { AppsAnswer } from './api/core-apps'
import type { ConfigAnswer } from './api/core-config'
import type { HomeAnswer } from './api/core-home'
import type { ServicesAnswer } from './api/core-services'
import type { DownloadsStatus } from './api/downloads-status'
import type { TransferAnswer } from './api/downloads-transfer'
import type { TransfersAnswer } from './api/downloads-transfers'
import type { LibraryAnswer } from './api/healer-library'
import type { OverviewAnswer } from './api/healer-overview'
import type { QueueAnswer } from './api/healer-queue'
import type { HealerStatus } from './api/healer-status'

/** An answer of the engine's API, or why there is none. */
export type Answer<T> = { ok: true; data: T } | Failure

/** Said when the engine answered with something that is not JSON. */
export const UNREADABLE: Failure = {
	ok: false,
	status: 502,
	message: "octarr's engine answered in a way this page can't read. Reload to try again.",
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
	downloadsStatus: (request: Request) => Promise<Answer<DownloadsStatus>>
	/** One page of every download client's transfers, and every client's panel. */
	downloadsTransfers: (request: Request, query: URLSearchParams) => Promise<Answer<TransfersAnswer>>
	/** One transfer of one client, with its files, trackers and peers. */
	downloadsTransfer: (
		request: Request,
		client: string,
		id: string,
	) => Promise<Answer<TransferAnswer>>
}

export function createEngineApi(settings: EngineSettings, send: Fetch = fetch): EngineApi {
	async function get<T>(request: Request, path: string): Promise<Answer<T>> {
		const headers = new Headers({ [ENGINE_HEADER]: settings.secret })

		for (const name of RELAYED) {
			const value = request.headers.get(name)

			if (value !== null) {
				headers.set(name, value)
			}
		}

		let response: Response

		try {
			response = await send(`${settings.url}/api/v1/${path}`, { method: 'GET', headers })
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

	return {
		services: async (request) => get(request, 'core/services'),
		home: async (request) => get(request, 'core/home'),
		apps: async (request) => get(request, 'core/apps'),
		config: async (request) => get(request, 'core/config'),
		healerStatus: async (request) => get(request, 'healer/status'),
		healerOverview: async (request) => get(request, 'healer/overview'),
		healerLibrary: async (request) => get(request, 'healer/library'),
		healerQueue: async (request) => get(request, 'healer/queue'),
		downloadsStatus: async (request) => get(request, 'downloads/status'),
		downloadsTransfers: async (request, query) => {
			const search = query.toString()

			return get(request, search === '' ? 'downloads/transfers' : `downloads/transfers?${search}`)
		},
		downloadsTransfer: async (request, client, id) =>
			get(request, `downloads/transfers/${encodeURIComponent(client)}/${encodeURIComponent(id)}`),
	}
}

let api: EngineApi | undefined

/** The API of the engine that started this process. */
export function engineApi(): EngineApi {
	api ??= createEngineApi(engineSettings())

	return api
}
