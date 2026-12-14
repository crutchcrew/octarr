import * as v from 'valibot'

/**
 * The page's event stream, which every `<oc-live>` shares. It is open only while a region listens.
 *
 * The contract with the server that publishes it:
 *
 * - The stream is server-sent events (`Content-Type: text/event-stream`) at `/api/v1/events`, on
 *   the page's own origin. The browser sends the session cookie with the request.
 * - A change is an event named `change`. Its data is one line of JSON:
 *   `{"topics": ["downloads", "healer.incidents"], "version": 123}`. `topics` names what changed.
 *   `version` is a number that grows with every change. Nothing here depends on it yet: it is
 *   handed to the listeners as it came.
 * - The event never carries HTML or the changed data. A region that listens to a topic fetches
 *   its own fragment again.
 * - A topic is dot-separated words, like `healer.incidents`. A region listens to it by that name
 *   or by a dotted prefix of it: `healer` hears `healer.incidents`, and `heal` does not.
 * - A comment line (`: ping`) is the heartbeat. It keeps a quiet connection from being closed on
 *   the way, and the browser shows it to no script.
 * - The server sends no `retry:` field and needs no `Last-Event-ID`: after any break the stream
 *   is opened anew, and every region fetches once, because changes may have been missed.
 */
export const DEFAULT_STREAM_URL = '/api/v1/events'

/** The `<meta name>` whose `content` is the stream's address, for a page that moves it. */
export const STREAM_META = 'oc-live-stream'

/** `connecting` until the first answer, `open` while events arrive, `offline` after a break. */
export type StreamStatus = 'connecting' | 'open' | 'offline'

export interface StreamListener {
	/* The server said these topics changed. */
	change: (topics: readonly string[], version: number | undefined) => void
	/* The stream is open again after a break. Changes may have been missed in between. */
	reopen: () => void
	/* Called once as the listener joins, and on every change after. */
	status: (status: StreamStatus) => void
}

interface Stream {
	url: string
	listeners: Set<StreamListener>
	status: StreamStatus
	source: EventSource | undefined
	timer: ReturnType<typeof setTimeout> | undefined
	/* How many attempts in a row have failed. */
	failures: number
	/* Whether the stream broke since it last opened. */
	broken: boolean
}

const FIRST_WAIT = 1000

const LONGEST_WAIT = 30_000

const streams = new Map<string, Stream>()

/** Whether a topic a region listens to covers one the server named. */
export function topicMatches(listened: string, changed: string): boolean {
	return changed === listened || changed.startsWith(`${listened}.`)
}

/** The address as the page would resolve it, or undefined when it is on another origin. */
export function sameOrigin(address: string): URL | undefined {
	try {
		const url = new URL(address, document.baseURI)

		return url.origin === location.origin ? url : undefined
	} catch {
		return undefined
	}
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

function setStatus(stream: Stream, status: StreamStatus): void {
	stream.status = status

	for (const listener of stream.listeners) {
		listener.status(status)
	}
}

function open(stream: Stream): void {
	// The last listener may have left while this attempt waited
	if (streams.get(stream.url) !== stream || stream.source !== undefined) {
		return
	}

	// A stream opened while the page loads holds one of the few connections a browser gives an
	// origin, which the page's own files still need
	if (document.readyState !== 'complete') {
		addEventListener(
			'load',
			() => {
				open(stream)
			},
			{ once: true },
		)

		return
	}

	const source = new EventSource(stream.url)

	stream.source = source

	source.addEventListener('open', () => {
		// A source that was closed is not listened to, here and below, whatever it still says:
		// an event of a stream given up on would pass for the new stream's
		if (stream.source !== source) {
			return
		}

		stream.failures = 0
		setStatus(stream, 'open')

		if (stream.broken) {
			stream.broken = false

			for (const listener of stream.listeners) {
				listener.reopen()
			}
		}
	})

	source.addEventListener('change', (event: MessageEvent<string>) => {
		const change = parseChange(event.data)

		// An event that is not the contract's says nothing about what changed
		if (change === undefined || stream.source !== source) {
			return
		}

		for (const listener of stream.listeners) {
			listener.change(change.topics, change.version)
		}
	})

	source.addEventListener('error', () => {
		if (stream.source !== source) {
			return
		}

		// The browser tries again by itself after some failures and gives up for good after
		// others. Closing takes the choice from it: every break gets the same wait and one fetch
		source.close()
		stream.source = undefined
		stream.broken = true
		stream.timer = setTimeout(() => {
			stream.timer = undefined
			open(stream)
		}, backoff(stream.failures))
		stream.failures += 1
		setStatus(stream, 'offline')
	})
}

/**
 * Listens to the stream at `url`, which must be on the page's origin, and opens it for the first
 * listener. The function it returns stops listening, and closes the stream after the last one.
 */
export function subscribe(url: string, listener: StreamListener): () => void {
	let stream = streams.get(url)

	if (stream === undefined) {
		stream = {
			url,
			listeners: new Set(),
			status: 'connecting',
			source: undefined,
			timer: undefined,
			failures: 0,
			broken: false,
		}
		streams.set(url, stream)
	}

	const joined = stream

	joined.listeners.add(listener)
	listener.status(joined.status)
	open(joined)

	return () => {
		joined.listeners.delete(listener)

		if (joined.listeners.size > 0 || streams.get(url) !== joined) {
			return
		}

		streams.delete(url)
		clearTimeout(joined.timer)
		joined.source?.close()
		joined.source = undefined
	}
}
