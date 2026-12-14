/* What the page's event stream is made of: see `live.client.ts` for the contract. */

/**
 * `connecting` until the first answer, `open` while the stream is read, `offline` after a break
 * and `ended` once the server refused the session, after which nothing is asked again.
 */
export type StreamStatus = 'connecting' | 'open' | 'offline' | 'ended'

export interface StreamListener {
	/* The server said these topics changed. */
	change: (topics: readonly string[], version: number | undefined) => void
	/* The stream is open again after a break. Changes may have been missed in between. */
	reopen: () => void
	/* Called once as the listener joins, and on every change after. */
	status: (status: StreamStatus) => void
}

/* A document's one stream, and where its attempts stand. */
export interface Stream {
	/* The document whose stream this is. */
	doc: Document
	listeners: Set<StreamListener>
	status: StreamStatus
	/* Ends the request there is, as it waits for its answer and as it is read. */
	abort: AbortController | undefined
	/* The wait before the next attempt. */
	timer: ReturnType<typeof setTimeout> | undefined
	/* How many attempts in a row brought nothing. */
	failures: number
	/* Whether the stream broke since it last opened. */
	broken: boolean
	/* Waits for the document to load, while it does: one for the document, however many join. */
	onLoad: (() => void) | undefined
}

/* How an attempt ended: the session was refused, or it broke, maybe saying how long to wait. */
export type End = { kind: 'ended' } | { kind: 'broken'; retryAfter: number | undefined }
