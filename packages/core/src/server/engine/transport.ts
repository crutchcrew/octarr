import * as v from 'valibot'

import {
	ENGINE_HEADER,
	type EngineSettings,
	engineSettings,
	type Failure,
	type Fetch,
	RELAYED,
	UNREACHABLE,
} from '../engine'

/** An answer of the engine's API, or why there is none. */
export type Answer<T> = { ok: true; data: T } | Failure

/** A JSON-encoded write payload and any extra headers beside the engine's own. */
export interface Sending {
	body: string
	headers?: Record<string, string>
}

/** How each bounded app's server client reaches the engine's HTTP API. */
export interface Transport {
	/** A read under `/api/v1/`. */
	get: <T>(request: Request, path: string) => Promise<Answer<T>>
	/** A JSON-encoded write under `/internal/`. */
	post: <T>(request: Request, path: string, body: string) => Promise<Answer<T>>
	/** A call to `path` as it is, with what it sends. */
	call: <T>(request: Request, path: string, sending?: Sending) => Promise<Answer<T>>
}

/** Said when the engine answered with something that is not JSON. */
export const UNREADABLE: Failure = {
	ok: false,
	status: 502,
	message: "octarr's engine answered in a way this page can't read. Reload to try again.",
}

/** What every refusal of the API carries, whatever else it says. */
const Refusal = v.object({ message: v.string() })

/** `path` with `query` after it, or alone when the query is empty. */
export function withQuery(path: string, query: URLSearchParams): string {
	const search = query.toString()

	return search === '' ? path : `${path}?${search}`
}

/** Builds a transport talking to the engine at `settings`, using `send` for HTTP. */
export function createTransport(settings: EngineSettings, send: Fetch = fetch): Transport {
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
					: { method: 'POST', headers, body: written },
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

	async function post<T>(request: Request, path: string, body: string): Promise<Answer<T>> {
		return call(request, `/internal/${path}`, { body })
	}

	return { get, post, call }
}

let shared: Transport | undefined

/** The transport for the engine that started this process. */
export function engineTransport(): Transport {
	shared ??= createTransport(engineSettings())

	return shared
}
