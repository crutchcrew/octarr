/** Where a page is: its `location`, or anything else that has an address and an origin. */
export interface Place {
	href: string
	origin: string
}

/**
 * The address as a URL on the page's own origin, or undefined for any other. It is read against
 * the page's address and not `document.baseURI`: a `<base>` that found its way into the page must
 * not move the requests that carry the session's cookie. Only `http:` and `https:` count, and no
 * address with a user name or a password in it. `page` is this window's page unless another is
 * named.
 */
export function sameOrigin(address: string, page: Place = location): URL | undefined {
	let url: URL

	try {
		url = new URL(address, page.href)
	} catch {
		return undefined
	}

	const isWeb = url.protocol === 'http:' || url.protocol === 'https:'
	const isPlain = url.username === '' && url.password === ''

	return isWeb && isPlain && url.origin === page.origin ? url : undefined
}
