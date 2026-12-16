import { markFragmentResponse } from '@octarr/core/lib/fragment'
import { nonceOf } from '@octarr/core/lib/nonce'
import {
	cameThroughEngine,
	engineSettings,
	eventsVersionOf,
	userOf,
} from '@octarr/core/server/engine'
import { defineMiddleware } from 'astro:middleware'

/*
 * The engine in front decides everything about a request before it gets here: the body's size,
 * where a write came from, who is signed in and whether they may open the page
 * (`engine/crates/octarr-core/src/auth/gate.rs`). It also sets the security and cache headers on
 * the way out. What is left for the app is to answer nobody else, and to read who the engine says
 * is asking.
 */
export const onRequest = defineMiddleware(async ({ request, url, locals }, next) => {
	// Only the engine may ask, its own health probes included: anything else found the loopback
	// port on its own
	if (!cameThroughEngine(request, engineSettings().secret)) {
		return new Response('Forbidden\n', { status: 403 })
	}

	// Answered before anything else, so a health probe never renders a page
	if (url.pathname === '/healthz') {
		return new Response('ok\n', { headers: { 'Content-Type': 'text/plain; charset=utf-8' } })
	}

	locals.user = userOf(request)
	locals.eventsVersion = eventsVersionOf(request)
	locals.nonce = nonceOf(request)

	const response = await next()

	// A page's own HTML, whose headers are still the page's to set: a redirect made with
	// `Response.redirect` has headers nobody may change, and carries no HTML anyway
	if (response.headers.get('Content-Type')?.startsWith('text/html') === true) {
		markFragmentResponse(request, response.headers)
	}

	return response
})
