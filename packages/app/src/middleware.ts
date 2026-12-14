import type { APIContext } from 'astro'
import { defineMiddleware } from 'astro:middleware'

import { refused, SIGNED_OUT } from '#/lib/json'
import { currentSession, hasAccount } from '#/server/auth'
import { signInPath } from '#/server/auth/next-path'
import { isSameOrigin, isSecure } from '#/server/auth/origin'
import { MAX_BODY_BYTES } from '#/server/body-limit'
import { config } from '#/server/config'
import { cameThroughEngine } from '#/server/engine'

/** Pages a signed-out visitor may open, and the two endpoints the sign-in page's passkey button calls. */
const PUBLIC = new Set([
	'/login',
	'/setup',
	'/api/passkeys/authentication/options',
	'/api/passkeys/authentication/verify',
])

/**
 * The engine sets the first three on every response too, its own included, and its values win.
 * They stay here because the app also runs without the engine. Change a value in both places:
 * `SECURITY_HEADERS` in `engine/crates/octarr-core/src/server/mod.rs`.
 */
function secured(response: Response): Response {
	// Same-origin referrers keep `next` and other paths from leaking to sites we link to
	response.headers.set('Referrer-Policy', 'same-origin')
	response.headers.set('X-Content-Type-Options', 'nosniff')
	// No other site may frame octarr, so nothing can be laid over its buttons
	response.headers.set('X-Frame-Options', 'DENY')
	// A page drawn for one person, or one that carries a setup or sign-in form, must never be reused
	// by a cache in between
	response.headers.set('Cache-Control', 'private, no-store')

	return response
}

/**
 * Turns a signed-out request away: to a page, or, for an endpoint a script calls, with a status the
 * script can read. A redirect there would hand it the sign-in page as if that were the answer.
 */
function turnedAway(context: APIContext, to: string): Response {
	return context.url.pathname.startsWith('/api/') ? refused(SIGNED_OUT) : context.redirect(to, 303)
}

export const onRequest = defineMiddleware(async (context, next) => {
	const { request, url, cookies, locals } = context

	// Behind the engine, only the engine may ask, its own health probes included: anything else
	// found the loopback port on its own. Without the engine this lets everything through.
	if (!cameThroughEngine(request, config.engineSecret)) {
		return secured(new Response('Forbidden\n', { status: 403 }))
	}

	// Answered before anything else, so a health probe never touches the session or the database
	if (url.pathname === '/healthz') {
		return new Response('ok\n', { headers: { 'Content-Type': 'text/plain; charset=utf-8' } })
	}

	// Refused before any session work: a cross-site post never gets to act as the signed-in user
	if (!isSameOrigin(request, config.publicOrigin)) {
		return secured(new Response('Cross-site request refused\n', { status: 403 }))
	}

	// A body that says it is too large is turned away before it is read. One that doesn't say is cut
	// off by the adapter at the same size while it streams in.
	if (Number(request.headers.get('Content-Length') ?? 0) > MAX_BODY_BYTES) {
		return secured(new Response('Request too large\n', { status: 413 }))
	}

	locals.secure = isSecure(request, config.publicOrigin)

	const session = currentSession(cookies, locals.secure)

	locals.session = session
	locals.user = session?.user ?? null

	if (!hasAccount()) {
		return secured(url.pathname === '/setup' ? await next() : turnedAway(context, '/setup'))
	}

	if (url.pathname === '/setup') {
		return secured(context.redirect(session ? '/' : '/login', 303))
	}

	if (!session && !PUBLIC.has(url.pathname)) {
		return secured(turnedAway(context, signInPath(url)))
	}

	return secured(await next())
})
