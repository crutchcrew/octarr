/** The shapes of the engine's answers to the pages' questions, as [`engine.ts`](./engine.ts) checks them. */
import * as v from 'valibot'

/** What every answer that went through carries: the `Set-Cookie` lines for the page to relay. */
export const done = { ok: v.literal(true), setCookie: v.array(v.string()) }

export const Refusal = v.object({ ok: v.literal(false), status: v.number(), message: v.string() })

export const DoneAnswer = v.object(done)

/** Where the visitor goes next. Always a path of this site: the engine checked it. */
export const MovedAnswer = v.object({ ...done, location: v.string() })

const ListedPasskey = v.object({
	id: v.string(),
	name: v.string(),
	transports: v.array(v.string()),
	/** True when the passkey is synced to the user's other devices. */
	backedUp: v.boolean(),
	/** Unix time in milliseconds. */
	createdAt: v.number(),
	lastUsedAt: v.nullable(v.number()),
})

/** A passkey as the account page lists it. */
export type Passkey = v.InferOutput<typeof ListedPasskey>

export const PasskeysAnswer = v.object({ ...done, passkeys: v.array(ListedPasskey) })

/** Done, with the `Set-Cookie` lines to relay. */
export type Done = v.InferOutput<typeof DoneAnswer>

/** Done, and the visitor goes on to `location`. */
export type Moved = v.InferOutput<typeof MovedAnswer>

export const EventsAnswer = v.object({ ...done, version: v.number(), streams: v.number() })

export const PublishedAnswer = v.object({ ...done, version: v.number() })

/** The event bus as the events page shows it. */
export type EventsStatus = v.InferOutput<typeof EventsAnswer>

const ListedToken = v.object({
	/** The part of the token before its secret: it names the token and opens nothing. */
	id: v.string(),
	name: v.string(),
	scopes: v.array(v.string()),
	/** The username of the admin who made it. */
	createdBy: v.string(),
	/** The agent it was made for: one agent's tokens never answer what another of them proposed. */
	agent: v.nullable(v.string()),
	/** Unix time in milliseconds, like the rest. */
	createdAt: v.number(),
	lastUsedAt: v.nullable(v.number()),
	expiresAt: v.nullable(v.number()),
	revokedAt: v.nullable(v.number()),
})

/** An API token as the tokens page lists it. Its secret is never among it. */
export type ApiToken = v.InferOutput<typeof ListedToken>

export const TokensAnswer = v.object({
	...done,
	tokens: v.array(ListedToken),
	/** Every scope there is, in the order to show them. */
	scopes: v.array(v.string()),
	/** What a new token gets unless told otherwise. */
	defaultScopes: v.array(v.string()),
})

/** The tokens, and the scopes to offer for a new one. */
export type Tokens = v.InferOutput<typeof TokensAnswer>

/** A new token. `token` is shown once and kept nowhere: not by the engine, not by this process. */
export const CreatedTokenAnswer = v.object({ ...done, id: v.string(), token: v.string() })
