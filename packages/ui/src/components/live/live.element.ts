import { sameOrigin } from '../../lib/same-origin'
import { announce } from './live.announce'
import { topicMatches } from './live.change'
import { subscribe, type StreamListener, type StreamStatus } from './live.client'
import { fetchFragment, type Fragment } from './live.fragment'
import { morph, snapshot, type MorphResult } from './live.morph'

type State = 'idle' | 'refreshing' | 'stale' | 'offline'

/* Events that end what kept a swap from finishing: the focus leaves, a popup or dialog closes. */
const SETTLED = ['focusout', 'openchangecomplete', 'toggle', 'close'] as const

/* How long a fragment may take. One that takes longer is given up, so the region is never left waiting. */
const LONGEST_FETCH = 20_000

/* A fetch on its way. The region acts only on the answer to the one it holds. */
interface Request {
	abort: AbortController
	timer: ReturnType<typeof setTimeout> | undefined
}

/**
 * `<oc-live topic="downloads" src="/downloads/list-fragment">` keeps what the server rendered
 * inside it fresh. The server's event stream only says that a topic changed. The element then
 * fetches `src` again and morphs its content into what came back, so the page never reloads and
 * the reader keeps their place.
 *
 * `src` MUST be a route of this server that renders HTML, on the page's own origin. What it
 * answers is put into the page as HTML, with the session's rights. An address on another origin
 * is never fetched and a redirect is never followed. The fragment loses its scripts, frames and
 * handlers on the way in (see `morph`), as a second line behind the page's content security
 * policy: never point `src` at a route that echoes what a stranger wrote without escaping it.
 *
 * A fragment brings no scripts, so the page that holds the region loads the components its
 * fragments use.
 *
 * - `topic`: one or more topics, separated by spaces. A dotted prefix hears all below it.
 * - `src`: where the content comes from.
 * - `announce`: what a screen reader hears after a swap that changed something. Nothing if unset.
 * - `data-state`: `idle`, `refreshing` while it fetches, `stale` when the content may be out of
 *   date (the last fetch failed, or the session ended), `offline` while the stream is down.
 * - `oc-live:updated`: bubbles after every swap. `detail.changed` says whether the page changed,
 *   `detail.partial` whether something the reader was using was left for later.
 * - `oc-confirm-action:done` from inside it fetches at once.
 *
 * The stream is the page's, not the region's: see `live.client.ts` for where it is and what it
 * says. A page nobody looks at fetches and swaps nothing, and catches up with one fetch as it
 * shows again.
 */
class LiveElement extends HTMLElement {
	private leave: (() => void) | undefined

	private request: Request | undefined

	private status: StreamStatus = 'connecting'

	private remembered = false

	/* A fetch is owed: something changed during one, or while the page was hidden. */
	private owed = false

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
			this.stopped ||= status === 'ended'
			this.render()
		},
	}

	public connectedCallback(): void {
		// Before anything is swapped, and before the elements inside upgrade and write on
		// themselves, what is here is what the server sent
		if (!this.remembered) {
			this.remembered = true
			snapshot(this)
		}

		this.stopped = false
		this.failed = this.source() === undefined
		this.leave = subscribe(this.listener, this.ownerDocument)

		document.addEventListener('visibilitychange', this.drain)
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
		this.release()
		this.owed = false

		document.removeEventListener('visibilitychange', this.drain)
		this.removeEventListener('oc-confirm-action:done', this.onDone)

		for (const name of SETTLED) {
			this.removeEventListener(name, this.onSettled, true)
		}

		// Off the page it waits for nothing: the answer to its request is no longer taken
		this.render()
	}

	/**
	 * Fetches the content again and swaps it in. At most one fetch is on its way: a call during it
	 * is answered by one more fetch after, however many calls there were. A hidden page fetches
	 * nothing until it shows again, and then once.
	 */
	public refresh(): void {
		if (this.stopped || !this.isConnected) {
			return
		}

		if (this.request !== undefined || document.visibilityState === 'hidden') {
			this.owed = true

			return
		}

		const url = this.source()

		if (url === undefined) {
			this.failed = true
			this.render()

			return
		}

		const request: Request = { abort: new AbortController(), timer: undefined }

		request.timer = setTimeout(() => {
			this.finish(request, 'failed')
		}, LONGEST_FETCH)
		this.request = request
		this.render()

		fetchFragment(url, request.abort.signal).then(
			(fragment) => {
				this.finish(request, fragment)
			},
			() => {
				this.finish(request, 'failed')
			},
		)
	}

	private source(): URL | undefined {
		const src = this.getAttribute('src')

		return src === null || src === '' ? undefined : sameOrigin(src)
	}

	/* Forgets the request there is, and ends it if it is still on its way. */
	private release(): void {
		clearTimeout(this.request?.timer)
		this.request?.abort.abort()
		this.request = undefined
	}

	/*
	 * Every request ends here, whether it was answered, failed or ran out of time, and a region
	 * comes out of it the same way: no longer waiting, showing what it has, and fetching once
	 * more if that is owed.
	 */
	private finish(request: Request, fragment: Fragment): void {
		// Not the region's request any more: it left the page meanwhile, or gave the request up
		if (this.request !== request) {
			return
		}

		this.release()

		try {
			this.take(fragment)
		} catch {
			// A swap that throws leaves the page as far as it got: the content is marked stale
			this.failed = true
		}

		this.render()
		this.drain()
	}

	private take(fragment: Fragment): void {
		if (fragment === 'unauthorized') {
			this.stop()
		} else if (fragment === 'failed') {
			this.failed = true
		} else if (document.visibilityState === 'hidden') {
			// Nothing is swapped in, or said to a screen reader, on a page nobody looks at. What
			// came may be old by the time they do, so it is fetched again then
			this.owed = true
		} else {
			this.failed = false
			this.swap(fragment.html)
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
		this.owed = false
		this.leave?.()
		this.leave = undefined
		this.render()
	}

	private render(): void {
		let state: State = this.failed ? 'stale' : 'idle'

		if (this.stopped) {
			state = 'stale'
		} else if (this.request !== undefined) {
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

	/* Fetches what is owed, once nothing is on its way and the page can be seen. */
	private readonly drain = (): void => {
		if (this.owed && this.request === undefined && document.visibilityState !== 'hidden') {
			this.owed = false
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
