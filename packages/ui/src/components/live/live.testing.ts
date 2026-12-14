import { mock, spyOn, type Mock } from 'bun:test'

import type { StreamListener } from './live.client'
import { forgetPage } from './live.page'
import './live.element'

/** The address a `fetch` was called with. */
export function addressOf(input: RequestInfo | URL | undefined): string | undefined {
	if (input === undefined) {
		return undefined
	}

	return input instanceof Request ? input.url : new URL(input, location.href).href
}

/** What a fragment route answers: HTML, with a status of 200 unless `init` says otherwise. */
export function fragment(html: string, init: ResponseInit = {}): Response {
	return new Response(html, { headers: { 'Content-Type': 'text/html' }, ...init })
}

/** A stand-in for the server's side of one request for the stream, which a spec drives by hand. */
export class FakeStream {
	public readonly url: string

	public readonly init: RequestInit

	/* The page gave the request up. */
	public closed = false

	public readonly response: Promise<Response>

	private readonly answer = Promise.withResolvers<Response>()

	/* What the server answered with, once it has: a spec reads whether the page still holds it. */
	public body: ReadableStream<Uint8Array> | undefined

	private controller: ReadableStreamDefaultController<Uint8Array> | undefined

	public constructor(url: string, init: RequestInit) {
		this.url = url
		this.init = init
		this.response = this.answer.promise
		init.signal?.addEventListener('abort', () => {
			this.closed = true
			this.fail()
		})
	}

	/** The server answered: the stream is open, unless the status or the type say otherwise. */
	public open(type = 'text/event-stream', status = 200): void {
		this.body = new ReadableStream<Uint8Array>({
			start: (controller) => {
				this.controller = controller
			},
		})

		this.answer.resolve(new Response(this.body, { status, headers: { 'Content-Type': type } }))
	}

	/** The server answered with a status and no stream, and these headers. */
	public refuse(status: number, headers: HeadersInit = {}): void {
		this.answer.resolve(new Response('', { status, headers }))
	}

	/** The server says the version as the stream opened. */
	public hello(version: number): void {
		this.send(`event: hello\ndata: ${JSON.stringify({ version })}\n\n`)
	}

	/** The connection broke, before the answer or after it. */
	public fail(): void {
		this.answer.reject(new TypeError('Failed to fetch'))
		this.controller?.error(new TypeError('The connection was lost'))
		this.controller = undefined
	}

	/** The server ended the stream. */
	public end(): void {
		this.controller?.close()
		this.controller = undefined
	}

	/** These characters come off the wire. */
	public send(text: string): void {
		this.controller?.enqueue(new TextEncoder().encode(text))
	}

	/** The server says these topics changed. */
	public change(...topics: string[]): void {
		this.send(`event: change\ndata: ${JSON.stringify({ topics, version: 1 })}\n\n`)
	}
}

/** The pretend server of a spec: its streams, and what it answers every other request with. */
export interface FakeServer {
	/* Every request for the stream, oldest first. */
	streams: FakeStream[]
	/* Every other request: a region fetching its fragment. Answers an empty fragment until told otherwise. */
	fragments: Mock<(input: RequestInfo | URL, init?: RequestInit) => Promise<Response>>
}

/**
 * Puts a pretend server where the page finds `fetch`. A request for an event stream waits for the
 * spec to answer it. Call it in the test that drives the server.
 */
export function fakeServer(): FakeServer {
	// A new server is a new page: what the last page's stream was found to be is forgotten
	forgetPage()

	const server: FakeServer = { streams: [], fragments: mock(async () => fragment('')) }

	async function answer(input: RequestInfo | URL, init: RequestInit = {}): Promise<Response> {
		if (new Headers(init.headers).get('Accept') !== 'text/event-stream') {
			return server.fragments(input, init)
		}

		const stream = new FakeStream(addressOf(input) ?? '', init)

		server.streams.push(stream)

		return stream.response
	}

	// Bun's `fetch` carries a function of its own, which the stand-in has to carry too
	spyOn(globalThis, 'fetch').mockImplementation(
		Object.assign(answer, { preconnect: fetch.preconnect }),
	)

	return server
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

/**
 * Puts a region on the page as the server renders it: the topic `downloads` and a fragment route,
 * unless `attributes` say otherwise.
 */
export function mountLive(
	content: string,
	attributes: Record<string, string> = {},
): HTMLElementTagNameMap['oc-live'] {
	const live = document.createElement('oc-live')

	live.setAttribute('topic', 'downloads')
	live.setAttribute('src', '/downloads/list-fragment')

	for (const [name, value] of Object.entries(attributes)) {
		live.setAttribute(name, value)
	}

	live.innerHTML = content
	document.body.append(live)

	return live
}

/** Shows or hides the page, as switching tabs does. */
export function setVisibility(state: DocumentVisibilityState): void {
	Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
	document.dispatchEvent(new Event('visibilitychange'))
}

/**
 * Lets what was answered run through: a stream's chunk to its listeners, a fetch to its swap. It
 * does not go by a timer, so it works while a spec holds the clock.
 */
export async function settle(): Promise<void> {
	return new Promise((resolve) => {
		globalThis.setImmediate(resolve)
	})
}
