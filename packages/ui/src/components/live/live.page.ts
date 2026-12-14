import { sameOrigin } from '../../lib/same-origin'

/** Where the page's event stream is, unless the page names another place. */
export const DEFAULT_STREAM_URL = '/api/v1/events'

/** The `<meta name>` whose `content` is the stream's address, for a page that moves it. */
export const STREAM_META = 'oc-live-stream'

/* What the document's stream was found to be. It outlives every connection and every region. */
export interface Page {
	/* Where the stream is. Undefined when the page names an address that is not its own origin's. */
	url: URL | undefined
	/* The server refused the session: nothing is asked again in this document. */
	ended: boolean
}

let page: Page | undefined

/**
 * The document's stream: its address, read from the meta once, as the first region joins, and
 * whether it ended. A region that joins after the last one left finds both as they were, and
 * the meta is not read again.
 */
export function pageOf(): Page {
	if (page === undefined) {
		const address =
			document.querySelector(`meta[name="${STREAM_META}"]`)?.getAttribute('content') ??
			DEFAULT_STREAM_URL

		page = { url: sameOrigin(address), ended: false }
	}

	return page
}

/**
 * Forgets what the document's stream was found to be. Only specs need it: they use one document
 * for many pages.
 */
export function forgetPage(): void {
	page = undefined
}
