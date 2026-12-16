import type { DownloadsStatus } from '@octarr/core/api/downloads-status'
import type { TransferAnswer } from '@octarr/core/api/downloads-transfer'
import type { TransfersAnswer } from '@octarr/core/api/downloads-transfers'
import type { ClientsView, RestoreAnswer } from '@octarr/core/api/healer-runtime'
import {
	type Answer,
	engineTransport,
	type Transport,
	withQuery,
} from '@octarr/core/server/engine/transport'

import type { ClientControl } from '#/components/control'

/** The Downloads app's calls to the engine's API. */
export interface DownloadsApi {
	status: (request: Request) => Promise<Answer<DownloadsStatus>>
	/** One page of every download client's transfers, and every client's panel. */
	transfers: (request: Request, query: URLSearchParams) => Promise<Answer<TransfersAnswer>>
	/** One transfer of one client, with its files, trackers and peers. */
	transfer: (request: Request, client: string, id: string) => Promise<Answer<TransferAnswer>>
	/** Each download client beside what octarr wants of it. */
	clients: (request: Request) => Promise<Answer<ClientsView>>
	/** Proposes one control of a download client's panel. */
	clientControl: (
		request: Request,
		client: string,
		control: ClientControl,
	) => Promise<Answer<RestoreAnswer>>
}

/** The Downloads app's calls over `transport`. */
export function createDownloadsApi({ get, post }: Transport): DownloadsApi {
	return {
		status: async (request) => get(request, 'downloads/status'),
		transfers: async (request, query) => get(request, withQuery('downloads/transfers', query)),
		transfer: async (request, client, id) =>
			get(request, `downloads/transfers/${encodeURIComponent(client)}/${encodeURIComponent(id)}`),
		clients: async (request) => get(request, 'healer/clients'),
		clientControl: async (request, client, control) =>
			post(
				request,
				`healer/clients/${encodeURIComponent(client)}/control`,
				JSON.stringify(control),
			),
	}
}

let api: DownloadsApi | undefined

/** The Downloads API of the engine that started this process. */
export function downloadsApi(): DownloadsApi {
	api ??= createDownloadsApi(engineTransport())

	return api
}
