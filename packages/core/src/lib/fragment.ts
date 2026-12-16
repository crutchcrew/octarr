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

/**
 * The answer for a session that ended after the engine let the request through. A page goes back
 * to sign in. A live region's fetch gets an empty 401, as the engine gives one: a redirect would
 * hand the region the sign-in page to swap in, where a 401 tells it the session ended.
 */
export function signedOut(request: Request): Response {
	// The middleware says it differs by the fragment header, as it does for every page
	const headers = new Headers({ 'Cache-Control': 'private, no-store' })

	if (isFragment(request)) {
		return new Response(null, { status: 401, headers })
	}

	headers.set('Location', '/login')

	return new Response(null, { status: 303, headers })
}
