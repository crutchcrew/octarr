import { mock, type Mock } from 'bun:test'

import type { StreamListener } from './live.client'
import './live.element'

/** A stand-in for the browser's `EventSource`, which a spec drives by hand. */
export class FakeEventSource extends EventTarget {
	public readonly url: string

	public closed = false

	public constructor(url: string) {
		super()
		this.url = url
	}

	public close(): void {
		this.closed = true
	}

	/** The server answered: the stream is open. */
	public open(): void {
		this.dispatchEvent(new Event('open'))
	}

	/** The connection broke, or the server refused it. */
	public fail(): void {
		this.dispatchEvent(new Event('error'))
	}

	/** An event named `change` with this data, as it came off the wire. */
	public send(data: string): void {
		this.dispatchEvent(new MessageEvent('change', { data }))
	}

	/** The server says these topics changed. */
	public change(...topics: string[]): void {
		this.send(JSON.stringify({ topics, version: 1 }))
	}
}

/**
 * Puts the stand-in where the page finds `EventSource` and returns every stream opened from then
 * on, oldest first. Call it in the test that drives the streams.
 */
export function fakeEventSources(): FakeEventSource[] {
	const sources: FakeEventSource[] = []

	class Recorded extends FakeEventSource {
		public constructor(url: string) {
			super(url)
			sources.push(this)
		}
	}

	Object.assign(globalThis, { EventSource: Recorded })

	return sources
}

/** A listener of the stream whose every call a spec can read back. */
export interface FakeListener extends StreamListener {
	change: Mock<StreamListener['change']>
	reopen: Mock<StreamListener['reopen']>
	status: Mock<StreamListener['status']>
}

export function fakeListener(): FakeListener {
	return { change: mock(), reopen: mock(), status: mock() }
}

/* Every spec has its own stream address, so no stream of one lives on into the next. */
let streams = 0

/**
 * Puts a region on the page as the server renders it: the topic `downloads`, a fragment route and
 * a stream of its own, unless `attributes` say otherwise.
 */
export function mountLive(
	content: string,
	attributes: Record<string, string> = {},
): HTMLElementTagNameMap['oc-live'] {
	const live = document.createElement('oc-live')

	streams += 1
	live.setAttribute('topic', 'downloads')
	live.setAttribute('src', '/downloads/list-fragment')
	live.setAttribute('stream', `/events/${streams}`)

	for (const [name, value] of Object.entries(attributes)) {
		live.setAttribute(name, value)
	}

	live.innerHTML = content
	document.body.append(live)

	return live
}

/** What a fragment route answers: HTML, with a status of 200 unless `init` says otherwise. */
export function fragment(html: string, init: ResponseInit = {}): Response {
	return new Response(html, { headers: { 'Content-Type': 'text/html' }, ...init })
}

/** Shows or hides the page, as switching tabs does. */
export function setVisibility(state: DocumentVisibilityState): void {
	Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
	document.dispatchEvent(new Event('visibilitychange'))
}

/** Lets a fetch that was answered run through to its swap. */
export async function settle(): Promise<void> {
	return new Promise((resolve) => {
		setTimeout(resolve, 0)
	})
}

/** The address a `fetch` was called with. */
export function addressOf(input: RequestInfo | URL | undefined): string | undefined {
	if (input === undefined) {
		return undefined
	}

	return input instanceof Request ? input.url : new URL(input, location.href).href
}
