/**
 * The address as a URL on the page's own origin, or undefined for any other. It is read against
 * the page's address and not `document.baseURI`: a `<base>` that found its way into the page must
 * not move the requests that carry the session's cookie. Only `http:` and `https:` count, and no
 * address with a user name or a password in it.
 */
export function sameOrigin(address: string): URL | undefined {
	let url: URL

	try {
		url = new URL(address, location.href)
	} catch {
		return undefined
	}

	const isWeb = url.protocol === 'http:' || url.protocol === 'https:'
	const isPlain = url.username === '' && url.password === ''

	return isWeb && isPlain && url.origin === location.origin ? url : undefined
}
