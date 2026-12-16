import { CryptoHasher, env } from 'bun'
import { Buffer } from 'node:buffer'
import { timingSafeEqual } from 'node:crypto'

import * as v from 'valibot'

import {
	CreatedTokenAnswer,
	DoneAnswer,
	EventsAnswer,
	MovedAnswer,
	PasskeysAnswer,
	PublishedAnswer,
	Refusal,
	TokensAnswer,
	type Done,
	type EventsStatus,
	type Moved,
	type Passkey,
	type Tokens,
} from './engine-answers'

export type { ApiToken, Done, EventsStatus, Moved, Passkey, Tokens } from './engine-answers'

/** What the engine hands the web process it starts. */
export interface EngineSettings {
	/** `OCTARR_ENGINE_SECRET`: made up by the engine for this boot. Every request carries it, both ways. */
	secret: string
	/** `OCTARR_ENGINE_URL`: where the engine listens, as this process reaches it over loopback. */
	url: string
}

/** Said when the app was started on its own. */
export const NO_ENGINE =
	'octarr runs behind its engine, which starts this process itself. Start the engine instead: see the README.'

/**
 * The two settings the app has, or null when the engine didn't start it. Everything else is the
 * engine's to read and check: the app keeps no state and decides nothing, so it has nothing else
 * to configure.
 */
export function readEngineSettings(
	source: Record<string, string | undefined> = env,
): EngineSettings | null {
	const secret = source.OCTARR_ENGINE_SECRET ?? ''
	const url = source.OCTARR_ENGINE_URL ?? ''

	return secret === '' || url === '' ? null : { secret, url }
}

/**
 * The same, for code that can't go on without them: the app no longer runs on its own, because
 * the engine is the only way in and the only place a request is authenticated.
 */
export function engineSettings(source?: Record<string, string | undefined>): EngineSettings {
	const settings = readEngineSettings(source)

	if (settings === null) {
		throw new Error(NO_ENGINE)
	}

	return settings
}

/** The header the engine puts its secret in on every request it forwards or makes itself. */
export const ENGINE_HEADER = 'X-Octarr-Engine'

/**
 * The header the engine names the signed-in user in: their id, username and role as JSON, in
 * base64url. The engine removes whatever a client sent under this name, and the app reads it only
 * from a request that carries the secret.
 */
export const USER_HEADER = 'X-Octarr-User'

/**
 * The header the engine puts the event bus's version in, as it was when it forwarded the request.
 * A page writes it into `<meta name="oc-live-version">` so its live regions can tell whether they
 * missed a change between the render and their stream's `hello`.
 */
export const EVENTS_VERSION_HEADER = 'X-Octarr-Events-Version'

function digest(value: string): Buffer {
	return new CryptoHasher('sha256').update(value).digest()
}

/**
 * Whether a request came from the engine: it carries the secret the engine made up for this boot
 * (`OCTARR_ENGINE_SECRET`).
 *
 * The engine is the only way in. It has checked the body's size and where a write came from,
 * settled who is signed in, and replaced the forwarding headers. Anything that reached the app's
 * loopback port without it skipped all of that.
 */
export function cameThroughEngine(request: Request, secret: string): boolean {
	const sent = request.headers.get(ENGINE_HEADER)

	// Digests have one length whatever was sent, so how long the comparison takes says nothing
	// about the secret, not even its length
	return sent !== null && timingSafeEqual(digest(sent), digest(secret))
}

/** The bus's version the engine sent with the request, as it came: digits, or null. */
export function eventsVersionOf(request: Request): string | null {
	const sent = request.headers.get(EVENTS_VERSION_HEADER)

	// The engine writes a whole number; anything else is not its value
	return sent !== null && /^\d{1,16}$/u.test(sent) ? sent : null
}

const SignedInUser = v.object({
	id: v.string(),
	username: v.string(),
	role: v.picklist(['admin', 'viewer']),
})

/** The signed-in user, as the engine names them. */
export type User = v.InferOutput<typeof SignedInUser>

const json = v.pipe(v.string(), v.parseJson())

/** Who the engine says is signed in, or null for a signed-out visitor. */
export function userOf(request: Request): User | null {
	const sent = request.headers.get(USER_HEADER)

	if (sent === null) {
		return null
	}

	// A value that isn't the engine's reads as nobody: the engine never sends one
	const decoded = v.safeParse(json, Buffer.from(sent, 'base64url').toString('utf8'))
	const user = v.safeParse(SignedInUser, decoded.success ? decoded.output : null)

	return user.success ? user.output : null
}

/** A refusal: the status for the page, and the words it shows. */
export interface Failure {
	ok: false
	status: number
	message: string
}

/** Said when the engine did not answer, or not in a shape this client knows. */
export const UNREACHABLE: Failure = {
	ok: false,
	status: 502,
	message: "octarr couldn't do that just now. Try again.",
}

/**
 * What the engine told this process about the visitor, handed back with a question about them:
 * their cookies, and the address, scheme and browser the engine settled on. The engine believes
 * these only together with the secret.
 */
export const RELAYED = ['Cookie', 'User-Agent', 'X-Forwarded-For', 'X-Forwarded-Proto']

export type Fetch = (url: string, init: RequestInit) => Promise<Response>

/**
 * One question for the engine: the route under `/internal/`, what was typed, and the shape of a
 * good answer.
 */
interface Question<Schema> {
	route: string
	answer: Schema
	form?: Record<string, string | number | string[] | null>
}

/**
 * The engine's routes for the pages (`/internal/…`), as the pages call them. The pages draw the
 * forms and show the answers; whether a password matches, a code is right or a session opens is
 * decided there, in `engine/crates/octarr-core/src/auth`.
 */
export interface EngineClient {
	/** Checks a username and password. `next` is the sign-in page's own parameter, as it came. */
	signIn: (
		request: Request,
		form: { username: string; password: string; next: string | null },
	) => Promise<Moved | Failure>
	/** Creates the first account and signs it in. */
	setUp: (
		request: Request,
		form: { code: string; username: string; password: string },
	) => Promise<Moved | Failure>
	/** Changes the visitor's password and signs out their other devices. */
	changePassword: (
		request: Request,
		form: { current: string; next: string },
	) => Promise<Done | Failure>
	/** Ends the visitor's session. The cookie goes either way. */
	signOut: (request: Request) => Promise<Moved | Failure>
	/** The visitor's passkeys, oldest first. */
	passkeys: (request: Request) => Promise<(Done & { passkeys: Passkey[] }) | Failure>
	/** The event bus's version and how many streams are open. Admins only. */
	events: (request: Request) => Promise<EventsStatus | Failure>
	/** Publishes `core.test` on the event bus. Admins only. */
	publishTestEvent: (request: Request) => Promise<(Done & { version: number }) | Failure>
	/** Every API token, newest first. Admins only. */
	tokens: (request: Request) => Promise<Tokens | Failure>
	/**
	 * Makes an API token. `expiresInDays` null lives until it is revoked; `agent` null makes the
	 * token an agent of its own. Admins only.
	 */
	createToken: (
		request: Request,
		form: { name: string; agent: string | null; scopes: string[]; expiresInDays: number | null },
	) => Promise<(Done & { id: string; token: string }) | Failure>
	/** Revokes an API token at once. Admins only. */
	revokeToken: (request: Request, form: { id: string }) => Promise<Done | Failure>
}

export function createEngineClient(settings: EngineSettings, send: Fetch = fetch): EngineClient {
	async function ask<Schema extends v.GenericSchema>(
		request: Request,
		{ route, answer, form = {} }: Question<Schema>,
	): Promise<v.InferOutput<Schema> | Failure> {
		const headers = new Headers({
			'Content-Type': 'application/json',
			[ENGINE_HEADER]: settings.secret,
		})

		for (const name of RELAYED) {
			const value = request.headers.get(name)

			if (value !== null) {
				headers.set(name, value)
			}
		}

		try {
			const response = await send(`${settings.url}/internal/${route}`, {
				method: 'POST',
				headers,
				body: JSON.stringify(form),
			})

			const sent: unknown = await response.json()
			const refused = v.safeParse(Refusal, sent)

			if (refused.success) {
				return refused.output
			}

			const parsed = v.safeParse(answer, sent)

			return response.ok && parsed.success ? parsed.output : UNREACHABLE
		} catch {
			// The engine is this process's parent: it is restarting, or shutting both down
			return UNREACHABLE
		}
	}

	return {
		signIn: async (request, form) =>
			ask(request, { route: 'auth/sign-in', answer: MovedAnswer, form }),
		setUp: async (request, form) =>
			ask(request, { route: 'auth/set-up', answer: MovedAnswer, form }),
		changePassword: async (request, form) =>
			ask(request, { route: 'auth/change-password', answer: DoneAnswer, form }),
		signOut: async (request) => ask(request, { route: 'auth/sign-out', answer: MovedAnswer }),
		passkeys: async (request) => ask(request, { route: 'auth/passkeys', answer: PasskeysAnswer }),
		events: async (request) => ask(request, { route: 'events', answer: EventsAnswer }),
		publishTestEvent: async (request) =>
			ask(request, { route: 'events/test', answer: PublishedAnswer }),
		tokens: async (request) => ask(request, { route: 'auth/tokens', answer: TokensAnswer }),
		createToken: async (request, form) =>
			ask(request, { route: 'auth/tokens/create', answer: CreatedTokenAnswer, form }),
		revokeToken: async (request, form) =>
			ask(request, { route: 'auth/tokens/revoke', answer: DoneAnswer, form }),
	}
}

let client: EngineClient | undefined

/** The client for the engine that started this process. */
export function engine(): EngineClient {
	client ??= createEngineClient(engineSettings())

	return client
}

/** Adds the `Set-Cookie` lines the engine answered with to the page's response. */
export function relayCookies(headers: Headers, outcome: { setCookie: string[] }): void {
	for (const cookie of outcome.setCookie) {
		headers.append('Set-Cookie', cookie)
	}
}

/** 303 to where the engine said the visitor goes next, with the cookies it set on the way. */
export function moved(outcome: { location: string; setCookie: string[] }): Response {
	const headers = new Headers({ Location: outcome.location })

	relayCookies(headers, outcome)

	return new Response(null, { status: 303, headers })
}
