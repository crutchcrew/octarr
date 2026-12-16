/**
 * The header the engine hands a page its nonce in: one for this response alone, named in the
 * Content-Security-Policy the engine writes on it (`engine/crates/octarr-core/src/server/policy.rs`).
 */
export const NONCE_HEADER = 'X-Octarr-Nonce'

/**
 * The page's nonce, or null when the engine sent none. A page puts it on what it writes inline,
 * and in `<meta property="csp-nonce">` for the component SDK's styles. Only base64, as the engine
 * writes it, so it can go into an attribute as it is.
 */
export function nonceOf(request: Request): string | null {
	const sent = request.headers.get(NONCE_HEADER)

	return sent !== null && /^[\w+/-]{16,64}={0,2}$/u.test(sent) ? sent : null
}
