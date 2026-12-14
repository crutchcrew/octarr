import {
	DEFAULT_STREAM_URL,
	sameOrigin,
	STREAM_META,
	subscribe,
	topicMatches,
	type StreamListener,
	type StreamStatus,
} from './live.client'
import { fetchFragment } from './live.fragment'
import { morph, snapshot, type MorphResult } from './live.morph'

type State = 'idle' | 'refreshing' | 'stale' | 'offline'

/* Events that end what kept a swap from finishing: the focus leaves, a popup or dialog closes. */
const SETTLED = ['focusout', 'openchangecomplete', 'toggle', 'close'] as const

/*
 * The page's one polite live region. Each message is a new node, so the same words are read again
 * the next time.
 */
function announce(message: string): void {
	let region = document.querySelector<HTMLElement>('[data-oc-live-announcer]')

	if (region === null) {
		region = document.createElement('div')
		region.dataset.ocLiveAnnouncer = ''
		region.setAttribute('role', 'status')
		region.className = 'sr-only'
		document.body.append(region)
	}

	const text = document.createElement('span')

	text.textContent = message
	region.replaceChildren(text)
}

/**
 * `<oc-live topic="downloads" src="/downloads/list-fragment">` keeps what the server rendered
 * inside it fresh. The server's event stream only says that a topic changed. The element then
 * fetches `src` again and morphs its content into what came back, so the page never reloads and
 * the reader keeps their place.
 *
 * `src` MUST be a route of this server that renders HTML, on the page's own origin. What it
 * answers is put into the page as HTML, with the session's rights. An address on another origin
 * is refused, and the fragment's `<script>` elements are dropped, but nothing else is cleaned:
 * never point `src` at a route that echoes what a stranger wrote without escaping it.
 *
 * A fragment brings no scripts, so the page that holds the region loads the components its
 * fragments use.
 *
 * - `topic`: one or more topics, separated by spaces. A dotted prefix hears all below it.
 * - `src`: where the content comes from.
 * - `stream`: the event stream, if not `<meta name="oc-live-stream">` or `/api/v1/events`.
 * - `announce`: what a screen reader hears after a swap that changed something. Nothing if unset.
 * - `data-state`: `idle`, `refreshing` while it fetches, `stale` when the content may be out of
 *   date (the last fetch failed, or the session ended), `offline` while the stream is down.
 * - `oc-live:updated`: bubbles after every swap. `detail.changed` says whether the page changed,
 *   `detail.partial` whether something the reader was using was left for later.
 * - `oc-confirm-action:done` from inside it fetches at once.
 */
class LiveElement extends HTMLElement {
	private leave: (() => void) | undefined

	private abort: AbortController | undefined

	private status: StreamStatus = 'connecting'

	private remembered = false

	/* A fetch is on its way. */
	private fetching = false

	/* A change came while one was: one more fetch follows it. */
	private queued = false

	/* A change came while the page was hidden. */
	private missed = false

	/* The last swap left something the reader was using. */
	private partial = false

	/* The last fetch brought nothing to show. */
	private failed = false

	/* The session ended. Nothing is fetched until the element joins a page again. */
	private stopped = false

	private readonly listener: StreamListener = {
		change: (topics) => {
			const listened = (this.getAttribute('topic') ?? '').split(/\s+/u).filter(Boolean)

			if (listened.some((own) => topics.some((topic) => topicMatches(own, topic)))) {
				this.refresh()
			}
		},
		reopen: () => {
			this.refresh()
		},
		status: (status) => {
			this.status = status
			this.render()
		},
	}

	public connectedCallback(): void {
		// Before anything is swapped, what is here is what the server sent
		if (!this.remembered) {
			this.remembered = true
			snapshot(this)
		}

		const address =
			this.getAttribute('stream') ??
			document.querySelector(`meta[name="${STREAM_META}"]`)?.getAttribute('content') ??
			DEFAULT_STREAM_URL

		const stream = sameOrigin(address)

		this.stopped = false
		this.failed = this.source() === undefined
		this.status = stream === undefined ? 'offline' : 'connecting'
		this.leave = stream === undefined ? undefined : subscribe(stream.href, this.listener)

		document.addEventListener('visibilitychange', this.onVisibilityChange)
		this.addEventListener('oc-confirm-action:done', this.onDone)

		for (const name of SETTLED) {
			// Captured, because the SDK's events and `toggle` do not bubble
			this.addEventListener(name, this.onSettled, true)
		}

		this.render()
	}

	public disconnectedCallback(): void {
		this.leave?.()
		this.leave = undefined
		this.abort?.abort()
		this.queued = false
		this.missed = false

		document.removeEventListener('visibilitychange', this.onVisibilityChange)
		this.removeEventListener('oc-confirm-action:done', this.onDone)

		for (const name of SETTLED) {
			this.removeEventListener(name, this.onSettled, true)
		}
	}

	/**
	 * Fetches the content again and swaps it in. At most one fetch is on its way: a call during it
	 * is answered by one more fetch after, however many calls there were. A hidden page fetches
	 * nothing until it shows again.
	 */
	public refresh(): void {
		if (this.stopped || !this.isConnected) {
			return
		}

		if (document.visibilityState === 'hidden') {
			this.missed = true

			return
		}

		if (this.fetching) {
			this.queued = true

			return
		}

		// A swap that throws leaves the page as far as it got: the content is marked stale
		this.load().catch(() => {
			this.fetching = false
			this.failed = true
			this.render()
		})
	}

	private source(): URL | undefined {
		const src = this.getAttribute('src')

		return src === null || src === '' ? undefined : sameOrigin(src)
	}

	private async load(): Promise<void> {
		const url = this.source()

		if (url === undefined) {
			this.failed = true
			this.render()

			return
		}

		const abort = new AbortController()

		this.abort = abort
		this.fetching = true
		this.render()

		const fragment = await fetchFragment(url, abort.signal)

		this.fetching = false

		// The element left the page while the answer was on its way
		if (abort.signal.aborted) {
			return
		}

		if (fragment === 'unauthorized') {
			this.stop()

			return
		}

		this.failed = fragment === 'failed'

		if (fragment !== 'failed') {
			this.swap(fragment.html)
		}

		this.render()

		if (this.queued) {
			this.queued = false
			this.refresh()
		}
	}

	private swap(html: string): void {
		const detail: MorphResult = morph(this, html)
		const message = this.getAttribute('announce')

		this.partial = detail.partial
		this.dispatchEvent(new CustomEvent('oc-live:updated', { bubbles: true, detail }))

		if (detail.changed && message !== null && message !== '') {
			announce(message)
		}
	}

	/* The session ended: what is on the page stays, marked stale, and nothing more is asked for. */
	private stop(): void {
		this.stopped = true
		this.queued = false
		this.leave?.()
		this.leave = undefined
		this.render()
	}

	private render(): void {
		let state: State = this.failed ? 'stale' : 'idle'

		if (this.stopped) {
			state = 'stale'
		} else if (this.fetching) {
			state = 'refreshing'
		} else if (this.status === 'offline') {
			state = 'offline'
		}

		this.dataset.state = state
		this.toggleAttribute('aria-busy', false)

		if (state === 'refreshing') {
			this.setAttribute('aria-busy', 'true')
		}
	}

	private readonly onVisibilityChange = (): void => {
		if (document.visibilityState !== 'hidden' && this.missed) {
			this.missed = false
			this.refresh()
		}
	}

	private readonly onDone = (): void => {
		this.refresh()
	}

	private readonly onSettled = (): void => {
		if (this.partial) {
			this.partial = false
			this.refresh()
		}
	}
}

declare global {
	interface HTMLElementTagNameMap {
		'oc-live': LiveElement
	}
}

if (customElements.get('oc-live') === undefined) {
	customElements.define('oc-live', LiveElement)
}
