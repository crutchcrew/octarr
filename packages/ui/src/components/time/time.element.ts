import { unwatch, watch, type Ticking } from './time.client'
import { describers, formatFull, UNKNOWN_TIME, type TimeFormat } from './time.format'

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

/*
 * What the element last wrote, and the `datetime` it wrote it for. Without a title it wrote the
 * value in place of words it had made before, as no time could be read.
 */
interface Written {
	datetime: string
	text: string
	title: string | null
}

/**
 * `<oc-time>` wraps a `<time datetime="…">` the server wrote with the date and time in words.
 * Upgraded, it reads "3 minutes ago" (or the reader's own date and time, or the time passed since,
 * by `format`), keeps the full date and time as the `title`, and stays true as time passes. A
 * `datetime` that is no date is shown as it is written, in place of words made for another time.
 */
class TimeElement extends HTMLElement implements Ticking {
	public static readonly observedAttributes = ['format']

	/*
	 * One observer for every time on the page. A region that is fetched again writes the server's
	 * text back into the `<time>`, or gives it another `datetime`: the element then writes its own
	 * again. It hears its own writes too, and passes over them.
	 */
	private static readonly foreign = new MutationObserver((records) => {
		const hosts = new Set<TimeElement>()

		for (const record of records) {
			const node = record.target instanceof Element ? record.target : record.target.parentElement
			const host = node?.closest('oc-time')

			if (host instanceof TimeElement && host.isConnected && !host.isAsWritten()) {
				hosts.add(host)
			}
		}

		for (const host of hosts) {
			host.update()
		}
	})

	public due: number | undefined

	private written: Written | undefined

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
		const datetime = time?.getAttribute('datetime') ?? ''
		const then = Date.parse(datetime)

		if (time === null || Number.isNaN(then)) {
			this.due = undefined
			this.retract(time, datetime)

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
		this.written = { datetime, text: view.text, title }
	}

	/* Whether the `<time>` still reads what this element wrote for the `datetime` it has. */
	private isAsWritten(): boolean {
		const time = this.querySelector('time')

		return (
			time !== null &&
			time.getAttribute('datetime') === this.written?.datetime &&
			time.textContent === this.written.text &&
			time.getAttribute('title') === this.written.title
		)
	}

	/*
	 * Without a time to read, the server's own text stays as it is. What this element wrote for
	 * an earlier `datetime` does not: it would stand for a time that is gone, or for a value that
	 * is no longer there. The value itself is shown in its place, and kept up with.
	 */
	private retract(time: HTMLElement | null, datetime: string): void {
		const { written } = this

		this.written = undefined

		if (time === null || written === undefined) {
			return
		}

		if (written.title !== null && time.getAttribute('title') === written.title) {
			time.removeAttribute('title')
		}

		if (time.textContent !== written.text) {
			return
		}

		const text = datetime === '' ? UNKNOWN_TIME : datetime

		if (time.textContent !== text) {
			time.textContent = text
		}

		this.written = { datetime, text, title: null }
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
