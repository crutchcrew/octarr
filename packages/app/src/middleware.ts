import { defineMiddleware } from 'astro:middleware'

import { currentSession, hasAccount } from '#/server/auth'
import { signInPath } from '#/server/auth/next-path'
import { isSameOrigin, isSecure } from '#/server/auth/origin'
import { config } from '#/server/config'

/** Pages a signed-out visitor may open. */
const PUBLIC = new Set(['/login', '/setup'])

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

export const onRequest = defineMiddleware(async (context, next) => {
	const { request, url, cookies, locals } = context

	// Answered before anything else, so a health probe never touches the session or the database
	if (url.pathname === '/healthz') {
		return new Response('ok\n', { headers: { 'Content-Type': 'text/plain; charset=utf-8' } })
	}

	// Refused before any session work: a cross-site post never gets to act as the signed-in user
	if (!isSameOrigin(request, config.publicOrigin)) {
		return secured(new Response('Cross-site request refused\n', { status: 403 }))
	}

	locals.secure = isSecure(request, config.publicOrigin)

	const session = currentSession(cookies, locals.secure)

	locals.session = session
	locals.user = session?.user ?? null

	if (!hasAccount()) {
		return secured(url.pathname === '/setup' ? await next() : context.redirect('/setup', 303))
	}

	if (url.pathname === '/setup') {
		return secured(context.redirect(session ? '/' : '/login', 303))
	}

	if (!session && !PUBLIC.has(url.pathname)) {
		return secured(context.redirect(signInPath(url), 303))
	}

	return secured(await next())
})
