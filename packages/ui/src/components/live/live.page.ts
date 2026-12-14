import { sameOrigin } from '../../lib/same-origin'

/** Where the page's event stream is, unless the page names another place. */
export const DEFAULT_STREAM_URL = '/api/v1/events'

/** The `<meta name>` whose `content` is the stream's address, for a page that moves it. */
export const STREAM_META = 'oc-live-stream'

/* What a document's stream was found to be. It outlives every connection and every region. */
export interface Page {
	/*
	 * Where the stream is. Undefined when the document names an address that is not its own
	 * origin's, or has no window to ask from.
	 */
	url: URL | undefined
	/* The server refused the session: nothing is asked again in this document. */
	ended: boolean
}

/* Every document a region joined: the page's own, or another, as when a region was moved into it. */
const pages = new WeakMap<Document, Page>()

/**
 * A document's stream: its address, read from that document's meta once, as its first region
 * joins, against that document's own address, and whether it ended. A region that joins after
 * the last one left finds both as they were, and the meta is not read again.
 */
export function pageOf(doc: Document): Page {
	let page = pages.get(doc)

	if (page === undefined) {
		const address =
			doc.querySelector(`meta[name="${STREAM_META}"]`)?.getAttribute('content') ??
			DEFAULT_STREAM_URL

		const place = doc.defaultView?.location

		page = { url: place === undefined ? undefined : sameOrigin(address, place), ended: false }
		pages.set(doc, page)
	}

	return page
}

/**
 * Forgets what a document's stream was found to be. Only specs need it: they use one document
 * for many pages.
 */
export function forgetPage(doc: Document = document): void {
	pages.delete(doc)
}
