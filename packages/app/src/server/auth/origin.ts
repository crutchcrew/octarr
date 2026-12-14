const SAFE_METHODS = new Set(['GET', 'HEAD', 'OPTIONS'])

/**
 * True when a request that changes something came from our own pages. Browsers send `Origin` on
 * every form post and fetch that isn't a plain GET, so a request without one that can't otherwise
 * prove where it came from is refused.
 */
export function isSameOrigin(request: Request, publicOrigin?: string): boolean {
	if (SAFE_METHODS.has(request.method)) {
		return true
	}

	const sent = request.headers.get('Origin')

	if (sent === null) {
		return request.headers.get('Sec-Fetch-Site') === 'same-origin'
	}

	if (publicOrigin !== undefined) {
		return sent === publicOrigin
	}

	// With no configured origin, the host the browser asked for is what a page of ours would name.
	// The scheme is left out of the comparison: a proxy that ends TLS in front changes it, and the
	// request alone can't tell. Another site still fails here, because its origin names its own host.
	const host = request.headers.get('Host')

	return host !== null && URL.canParse(sent) && new URL(sent).host === host
}

/**
 * Whether browsers reach the site over HTTPS, which decides the session cookie's `Secure` flag.
 * `X-Forwarded-Proto` is believed without a trusted-proxy list because a lie only hurts the liar:
 * claiming HTTPS over plain HTTP makes the browser drop the cookie it was about to get.
 */
export function isSecure(request: Request, publicOrigin?: string): boolean {
	if (publicOrigin !== undefined) {
		return publicOrigin.startsWith('https:')
	}

	return request.headers.get('X-Forwarded-Proto') === 'https' || request.url.startsWith('https:')
}
