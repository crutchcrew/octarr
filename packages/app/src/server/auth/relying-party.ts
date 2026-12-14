import { isSecure } from './origin'

/** The site as passkeys know it. */
export interface RelyingParty {
	/** The host name passkeys are bound to, without scheme or port. A browser only offers a passkey on the host it was made for. */
	id: string
	/** The origin a browser reports when one of our own pages asks for a passkey. */
	origin: string
}

/**
 * Where a request's passkeys belong: the configured origin when there is one, otherwise the host
 * the browser asked for. Never `request.url`, which the Node adapter builds from localhost. Null
 * when the request names no usable host.
 *
 * The `Host` header is believed for the same reason the origin check believes it: a visitor's
 * browser sends the host it is really on, and a passkey made for another host is of no use here.
 */
export function relyingParty(request: Request, publicOrigin?: string): RelyingParty | null {
	const host = request.headers.get('Host')
	const scheme = isSecure(request) ? 'https' : 'http'
	const origin = publicOrigin ?? (host === null ? null : `${scheme}://${host}`)

	if (origin === null || !URL.canParse(origin)) {
		return null
	}

	const url = new URL(origin)

	// Through the parser, so a default port a client spelled out is dropped the way browsers drop it
	return { id: url.hostname, origin: url.origin }
}
