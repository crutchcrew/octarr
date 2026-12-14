/**
 * The request header that marks a region fetching its fragment, with the value `1`. A route can
 * answer it with the fragment alone, and with 401 instead of a redirect to the sign-in page.
 */
export const FRAGMENT_HEADER = 'Oc-Fragment'

/** What a fetch came back with: the HTML, the end of the session, or nothing to show. */
export type Fragment = { html: string } | 'unauthorized' | 'failed'

/**
 * Fetches a region's content from its own server, with the session's cookie. It never throws.
 * Only a 2xx answer that is HTML counts. A redirect is not followed and fails the fetch: the
 * browser would follow it anywhere, another origin included, before a script could look, and a
 * session that ended often answers with a redirect to the sign-in page, which would arrive here
 * as a page that loaded fine.
 */
export async function fetchFragment(url: URL, signal: AbortSignal): Promise<Fragment> {
	try {
		const response = await fetch(url, {
			headers: { Accept: 'text/html', [FRAGMENT_HEADER]: '1' },
			credentials: 'same-origin',
			redirect: 'error',
			signal,
		})

		if (response.status === 401) {
			return 'unauthorized'
		}

		if (!response.ok || response.headers.get('Content-Type')?.includes('text/html') !== true) {
			return 'failed'
		}

		return { html: await response.text() }
	} catch {
		return 'failed'
	}
}
