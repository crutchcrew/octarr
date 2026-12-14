/**
 * The request header a live region sends when it fetches its own content again, with the value
 * `1`. A page that has a region answers it with the region alone: no document, no navigation.
 * The engine answers a signed-out one with 401 instead of a redirect to the sign-in page.
 */
export const FRAGMENT_HEADER = 'Oc-Fragment'

/** Whether a request asks for a page's live region rather than the whole page. */
export function isFragment(request: Request): boolean {
	return request.headers.get(FRAGMENT_HEADER) === '1'
}

/**
 * Marks a page's response as one that differs by {@link FRAGMENT_HEADER}, and a fragment as
 * never to be kept: it is one person's data, fetched to replace what their page shows.
 */
export function markFragmentResponse(request: Request, headers: Headers): void {
	headers.append('Vary', FRAGMENT_HEADER)

	if (isFragment(request)) {
		headers.set('Cache-Control', 'private, no-store')
	}
}
