import * as v from 'valibot'

import { sameOrigin } from '../../lib/same-origin'
import { EventParser, type StreamEvent } from './live.events'

/**
 * The page's event stream, which every `<oc-live>` shares: one request, open only while a region
 * listens. It is read with `fetch` and not `EventSource`, which follows a redirect wherever it
 * leads and hides the status of a refusal, so a session that ended would look like an outage and
 * be retried for ever.
 *
 * The contract with the server that publishes it:
 *
 * - The stream is at `/api/v1/events`, on the page's own origin. A page that moves it names the
 *   address in `<meta name="oc-live-stream" content="…">`, which is read once, as the first
 *   region joins. An address on another origin is never asked.
 * - The request is a `GET` with `Accept: text/event-stream` and the session's cookie, and nothing
 *   else: no `Last-Event-ID`, no query.
 * - The answer is 200 with `Content-Type: text/event-stream`, never a redirect: one fails the
 *   request like an outage. It should not be cached or buffered on the way.
 * - 401 or 403 says the session may not listen. That ends it for the page: every region shows
 *   stale and nothing is asked again until the page is loaded anew.
 * - Any other answer, a request that fails and a stream that ends are a break. The stream is
 *   asked for again after a wait (see `backoff`), and once it answers every region fetches once,
 *   because changes may have been missed.
 * - A change is an event named `change`. Its data is one line of JSON:
 *   `{"topics": ["downloads", "healer.incidents"], "version": 123}`. `topics` names what changed.
 *   `version` is a number that grows with every change. Nothing here depends on it yet: it is
 *   handed to the listeners as it came.
 * - The event never carries HTML or the changed data. A region that listens to a topic fetches
 *   its own fragment again.
 * - A topic is dot-separated words, like `healer.incidents`. A region listens to it by that name
 *   or by a dotted prefix of it: `healer` hears `healer.incidents`, and `heal` does not.
 * - A comment line (`: ping`) is the heartbeat, sent as the stream opens and whenever it has been
 *   quiet for a while. It keeps the connection from being closed on the way. The waits between
 *   attempts start over only once a stream has sent something, so a server that answers and hangs
 *   up at once is not asked every second.
 * - The server sends no `retry:` and no `id:`. Both are read past.
 */
export const DEFAULT_STREAM_URL = '/api/v1/events'

/** The `<meta name>` whose `content` is the stream's address, for a page that moves it. */
export const STREAM_META = 'oc-live-stream'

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

interface Stream {
	/* Where the stream is. Undefined when the page names an address that is not its own origin's. */
	url: URL | undefined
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
}

const FIRST_WAIT = 1000

const LONGEST_WAIT = 30_000

/* The page's one stream, while a region listens. */
let stream: Stream | undefined

/** Whether a topic a region listens to covers one the server named. */
export function topicMatches(listened: string, changed: string): boolean {
	return changed === listened || changed.startsWith(`${listened}.`)
}

/**
 * How long to wait before the next attempt: a second, doubling with every failure up to half a
 * minute, and a random half of that taken off. Without the randomness every open page would come
 * back at the same instant after the server restarts.
 */
export function backoff(failures: number): number {
	const ceiling = Math.min(LONGEST_WAIT, FIRST_WAIT * 2 ** failures)

	return ceiling / 2 + (Math.random() * ceiling) / 2
}

/* What a `change` event says, as the contract above has it. */
const Change = v.object({ topics: v.array(v.string()), version: v.optional(v.number()) })

/* The event's data is that, written as JSON. */
const ChangeData = v.pipe(v.string(), v.parseJson(), Change)

/** Reads the data of a `change` event. Undefined for anything that is not the contract's shape. */
export function parseChange(data: string): v.InferOutput<typeof Change> | undefined {
	const change = v.safeParse(ChangeData, data)

	return change.success ? change.output : undefined
}

function setStatus(current: Stream, status: StreamStatus): void {
	current.status = status

	for (const listener of current.listeners) {
		listener.status(status)
	}
}

function hear(current: Stream, event: StreamEvent): void {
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
async function read(
	current: Stream,
	url: URL,
	abort: AbortController,
): Promise<'ended' | 'broken'> {
	const response = await fetch(url, {
		headers: { Accept: 'text/event-stream' },
		credentials: 'same-origin',
		redirect: 'error',
		cache: 'no-store',
		signal: abort.signal,
	})

	if (response.status === 401 || response.status === 403) {
		return 'ended'
	}

	const isStream = response.headers.get('Content-Type')?.includes('text/event-stream') === true

	// An answer that came after the last region left is nobody's
	if (!response.ok || !isStream || response.body === null || current.abort !== abort) {
		return 'broken'
	}

	setStatus(current, 'open')

	if (current.broken) {
		current.broken = false

		for (const listener of current.listeners) {
			listener.reopen()
		}
	}

	const parser = new EventParser((event) => {
		hear(current, event)
	})

	const reader = response.body.getReader()
	const decoder = new TextDecoder()

	for (;;) {
		// oxlint-disable-next-line no-await-in-loop -- A stream is read one chunk after the other: there is nothing to run side by side
		const { done, value } = await reader.read()

		if (done) {
			return 'broken'
		}

		current.failures = 0
		parser.feed(decoder.decode(value, { stream: true }))
	}
}

function connect(current: Stream): void {
	const { url } = current

	// One request at a time, and none during a wait: the wait is what a break costs, and a region
	// that joins meanwhile does not shorten it
	if (
		stream !== current ||
		url === undefined ||
		current.abort !== undefined ||
		current.timer !== undefined ||
		current.status === 'ended'
	) {
		return
	}

	const abort = new AbortController()

	function finish(end: 'ended' | 'broken'): void {
		// Closed on purpose, as the last region left
		if (current.abort !== abort) {
			return
		}

		current.abort = undefined

		if (end === 'ended') {
			setStatus(current, 'ended')

			return
		}

		current.broken = true
		current.timer = setTimeout(() => {
			current.timer = undefined
			connect(current)
		}, backoff(current.failures))
		current.failures += 1
		setStatus(current, 'offline')
	}

	current.abort = abort
	read(current, url, abort).then(finish, () => {
		finish('broken')
	})
}

/* A stream opened while the page loads holds one of the few connections a browser gives an
   origin, which the page's own files still need. */
function onLoad(): void {
	if (stream !== undefined) {
		connect(stream)
	}
}

function start(current: Stream): void {
	if (document.readyState === 'complete') {
		connect(current)
	} else {
		// The same function every time, so the page has one such listener however many regions join
		addEventListener('load', onLoad, { once: true })
	}
}

function create(): Stream {
	const address =
		document.querySelector(`meta[name="${STREAM_META}"]`)?.getAttribute('content') ??
		DEFAULT_STREAM_URL

	const url = sameOrigin(address)

	return {
		url,
		listeners: new Set(),
		status: url === undefined ? 'offline' : 'connecting',
		abort: undefined,
		timer: undefined,
		failures: 0,
		broken: false,
	}
}

/**
 * Listens to the page's stream, and asks for it with the first listener. The function it returns
 * stops listening, and ends the request after the last one.
 */
export function subscribe(listener: StreamListener): () => void {
	stream ??= create()

	const joined = stream

	joined.listeners.add(listener)
	listener.status(joined.status)
	start(joined)

	return () => {
		joined.listeners.delete(listener)

		if (joined.listeners.size > 0 || stream !== joined) {
			return
		}

		const { abort } = joined

		stream = undefined
		removeEventListener('load', onLoad)
		clearTimeout(joined.timer)
		joined.timer = undefined
		joined.abort = undefined
		abort?.abort()
	}
}
