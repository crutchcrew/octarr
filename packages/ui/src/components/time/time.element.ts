import { unwatch, watch, type Ticking } from './time.client'
import { describers, formatFull, type TimeFormat } from './time.format'

const formats: readonly TimeFormat[] = ['relative', 'absolute', 'duration']

/* A language tag the browser does not know throws, and a page's `lang` is not ours to trust. */
function localeOf(element: Element): string | undefined {
	const lang = element.closest('[lang]')?.getAttribute('lang')

	if (lang === undefined || lang === null || lang === '') {
		return undefined
	}

	try {
		return Intl.getCanonicalLocales(lang)[0]
	} catch {
		return undefined
	}
}

/**
 * `<oc-time>` wraps a `<time datetime="…">` the server wrote with the date and time in words.
 * Upgraded, it reads "3 minutes ago" (or the reader's own date and time, or the time passed since,
 * by `format`), keeps the full date and time as the `title`, and stays true as time passes.
 */
class TimeElement extends HTMLElement implements Ticking {
	public static readonly observedAttributes = ['format']

	/*
	 * One observer for every time on the page. A region that is fetched again writes the server's
	 * text back into the `<time>`, or gives it another `datetime`: the element then writes its own
	 * again.
	 */
	private static readonly foreign = new MutationObserver((records) => {
		const hosts = new Set<TimeElement>()

		for (const record of records) {
			const node = record.target instanceof Element ? record.target : record.target.parentElement
			const host = node?.closest('oc-time')

			if (host instanceof TimeElement && host.isConnected) {
				hosts.add(host)
			}
		}

		for (const host of hosts) {
			host.update()
		}
	})

	public due: number | undefined

	public connectedCallback(): void {
		TimeElement.foreign.observe(this, {
			subtree: true,
			childList: true,
			characterData: true,
			attributes: true,
			attributeFilter: ['datetime'],
		})
		this.update()
	}

	public disconnectedCallback(): void {
		unwatch(this)
	}

	public attributeChangedCallback(): void {
		if (this.isConnected) {
			this.update()
		}
	}

	/** Writes the text for now and plans the next change. */
	public update(): void {
		this.tick(Date.now())
		watch(this)
	}

	public tick(now: number): void {
		const time = this.querySelector('time')
		const then = Date.parse(time?.getAttribute('datetime') ?? '')

		// Without a time to read, the server's text stays as it is
		if (time === null || Number.isNaN(then)) {
			this.due = undefined

			return
		}

		const format = formats.find((name) => name === this.getAttribute('format')) ?? 'relative'
		const locale = localeOf(this)
		const view = describers[format](then, now, locale)
		const title = formatFull(then, locale)

		// Written only when it differs: a write the observer hears as its own would never end
		if (time.textContent !== view.text) {
			time.textContent = view.text
		}

		if (time.getAttribute('title') !== title) {
			time.setAttribute('title', title)
		}

		this.due = view.due
	}
}

declare global {
	interface HTMLElementTagNameMap {
		'oc-time': TimeElement
	}
}

if (customElements.get('oc-time') === undefined) {
	customElements.define('oc-time', TimeElement)
}
