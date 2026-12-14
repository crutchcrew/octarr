import { backoff, retryAfterOf } from './live.backoff'
import { parseChange } from './live.change'
import { EventParser, type StreamEvent } from './live.events'
import { missedBeforeHello } from './live.hello'
import { pageOf } from './live.page'
import type { End, Stream, StreamListener, StreamStatus } from './live.stream'

export type { StreamListener, StreamStatus } from './live.stream'

/**
 * The page's event stream, which every `<oc-live>` shares: one request, open only while a region
 * listens. It is read with `fetch` and not `EventSource`, which follows a redirect wherever it
 * leads and hides the status of a refusal, so a session that ended would look like an outage and
 * be retried for ever.
 *
 * The contract with the server that publishes it:
 *
 * - The stream is at `/api/v1/events`, on the page's own origin. A page that moves it names the
 *   address in `<meta name="oc-live-stream" content="…">`, which is read once in the life of
 *   the document, as the first region joins. An address on another origin is never asked.
 * - The request is a `GET` with `Accept: text/event-stream` and the session's cookie, and nothing
 *   else: no `Last-Event-ID`, no query.
 * - The answer is 200, no other 2xx, with the media type `text/event-stream` (parameters such as
 *   `charset` are fine), never a redirect: one fails the request like an outage. It should not be
 *   cached or buffered on the way.
 * - 401 or 403 says the session may not listen. That ends it for the document: every region,
 *   those that join later included, shows stale and nothing is asked again until the page is
 *   loaded anew.
 * - Any other answer, a request that fails and a stream that ends are a break. The stream is
 *   asked for again after a wait (see `backoff`), and once it answers every region fetches once,
 *   because changes may have been missed. A 429 or 503 with `Retry-After` (seconds, or a date)
 *   waits at least that long, held between 1 s and a minute.
 * - The stream opens with an event named `hello`, whose data is `{"version": 123}`. A page that
 *   missed a change before it is told so (see `live.hello.ts`), and every region fetches once.
 * - A change is an event named `change`. Its data is one line of JSON:
 *   `{"topics": ["downloads", "healer.incidents"], "version": 123}`. `topics` names what changed.
 *   `version` is a number that grows with every change. Nothing here depends on it yet: it is
 *   handed to the listeners as it came.
 * - The event never carries HTML or the changed data. A region that listens to a topic fetches
 *   its own fragment again.
 * - A topic is dot-separated words, like `healer.incidents`. A region listens to it by that name
 *   or by a dotted prefix of it: `healer` hears `healer.incidents`, and `heal` does not.
 * - A comment line (`: ping`) is the heartbeat, sent whenever the stream has been quiet for a
 *   while. It keeps the connection from being closed on the way. The waits between
 *   attempts start over only once a stream has sent something, so a server that answers and hangs
 *   up at once is not asked every second.
 * - The server sends no `retry:` and no `id:`. Both are read past.
 */
/* Every document's one stream, while a region in it listens. */
const streams = new WeakMap<Document, Stream>()

const BROKEN: End = { kind: 'broken', retryAfter: undefined }

function setStatus(current: Stream, status: StreamStatus): void {
	current.status = status

	for (const listener of current.listeners) {
		listener.status(status)
	}
}

function hear(current: Stream, event: StreamEvent, reopened: boolean): void {
	if (event.name === 'hello') {
		if (missedBeforeHello(pageOf(current.doc), event.data, reopened)) {
			for (const listener of current.listeners) {
				listener.reopen()
			}
		}

		return
	}

	const change = event.name === 'change' ? parseChange(event.data) : undefined

	// An event that is not the contract's says nothing about what changed
	if (change === undefined) {
		return
	}

	for (const listener of current.listeners) {
		listener.change(change.topics, change.version)
	}
}

/*
 * Asks for the stream and reads it to its end. It says `ended` when the server refused the
 * session and `broken` for every other end, and throws where the request or the reading does.
 */
async function read(current: Stream, url: URL, abort: AbortController): Promise<End> {
	const response = await fetch(url, {
		headers: { Accept: 'text/event-stream' },
		credentials: 'same-origin',
		redirect: 'error',
		cache: 'no-store',
		signal: abort.signal,
	})

	if (response.status === 401 || response.status === 403) {
		return { kind: 'ended' }
	}

	const media = (response.headers.get('Content-Type') ?? '').split(';')[0]?.trim().toLowerCase()

	// An answer that came after the last region left is nobody's
	if (
		response.status !== 200 ||
		media !== 'text/event-stream' ||
		response.body === null ||
		current.abort !== abort
	) {
		return { kind: 'broken', retryAfter: retryAfterOf(response) }
	}

	setStatus(current, 'open')

	const reopened = current.broken

	if (reopened) {
		current.broken = false

		for (const listener of current.listeners) {
			listener.reopen()
		}
	}

	const parser = new EventParser((event) => {
		hear(current, event, reopened)
	})

	const reader = response.body.getReader()
	const decoder = new TextDecoder()

	try {
		for (;;) {
			// oxlint-disable-next-line no-await-in-loop -- A stream is read one chunk after the other: there is nothing to run side by side
			const { done, value } = await reader.read()

			if (done) {
				return BROKEN
			}

			current.failures = 0
			parser.feed(decoder.decode(value, { stream: true }))
		}
	} finally {
		// However the reading ended, a listener that threw included, the body is let go of
		reader.cancel().catch(ignore)
		reader.releaseLock()
	}
}

/* A body that will not cancel has nothing more to say. */
function ignore(): void {
	// Nothing to do
}

function connect(current: Stream): void {
	const page = pageOf(current.doc)
	const { url } = page

	// One request at a time, and none during a wait: the wait is what a break costs, and a region
	// that joins meanwhile does not shorten it
	if (
		streams.get(current.doc) !== current ||
		url === undefined ||
		current.abort !== undefined ||
		current.timer !== undefined ||
		page.ended
	) {
		return
	}

	const abort = new AbortController()

	function finish(end: End): void {
		// Closed on purpose, as the last region left
		if (current.abort !== abort) {
			return
		}

		current.abort = undefined
		// The attempt is over whichever way it went: an answer that was not read is not left open
		abort.abort()

		if (end.kind === 'ended') {
			page.ended = true
			setStatus(current, 'ended')

			return
		}

		current.broken = true
		current.timer = setTimeout(
			() => {
				current.timer = undefined
				connect(current)
			},
			Math.max(backoff(current.failures), end.retryAfter ?? 0),
		)
		current.failures += 1
		setStatus(current, 'offline')
	}

	current.abort = abort
	read(current, url, abort).then(finish, () => {
		finish(BROKEN)
	})
}

/*
 * A stream opened while its document loads holds one of the few connections a browser gives an
 * origin, which the page's own files still need.
 */
function start(current: Stream): void {
	const view = current.doc.defaultView

	if (current.doc.readyState === 'complete') {
		connect(current)
	} else if (view !== null && current.onLoad === undefined) {
		current.onLoad = () => {
			current.onLoad = undefined
			connect(current)
		}

		view.addEventListener('load', current.onLoad, { once: true })
	}
}

function create(doc: Document): Stream {
	const { url, ended } = pageOf(doc)

	let status: StreamStatus = url === undefined ? 'offline' : 'connecting'

	if (ended) {
		status = 'ended'
	}

	return {
		doc,
		listeners: new Set(),
		status,
		abort: undefined,
		timer: undefined,
		failures: 0,
		broken: false,
		onLoad: undefined,
	}
}

/**
 * Listens to the stream of a document, the page's own unless another is named, and asks for it
 * with the document's first listener. The function it returns stops listening, and ends the
 * request after the last one.
 */
export function subscribe(listener: StreamListener, doc: Document = document): () => void {
	const joined = streams.get(doc) ?? create(doc)

	streams.set(doc, joined)
	joined.listeners.add(listener)
	listener.status(joined.status)
	start(joined)

	return () => {
		joined.listeners.delete(listener)

		if (joined.listeners.size > 0 || streams.get(doc) !== joined) {
			return
		}

		const { abort, onLoad } = joined

		streams.delete(doc)

		if (onLoad !== undefined) {
			doc.defaultView?.removeEventListener('load', onLoad)
		}

		clearTimeout(joined.timer)
		joined.timer = undefined
		joined.abort = undefined
		abort?.abort()
	}
}
