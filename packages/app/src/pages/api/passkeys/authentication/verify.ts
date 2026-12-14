import type { APIContext } from 'astro'

import { MALFORMED, readJson, refused } from '#/lib/json'
import { AuthenticationBody } from '#/lib/passkey-json'
import { safeNextPath } from '#/server/auth/next-path'
import { signInWithPasskey } from '#/server/auth/passkey-requests'

export async function POST(context: APIContext): Promise<Response> {
	const { cookies, locals, request } = context
	const body = await readJson(request, AuthenticationBody)

	if (body === null) {
		return refused(MALFORMED)
	}

	const outcome = await signInWithPasskey(
		{ cookies, request, secure: locals.secure },
		{ response: body.response, peer: context.clientAddress },
	)

	// A script can't be redirected to a page, so it is told where the sign-in form would have gone
	return outcome.ok ? Response.json({ location: safeNextPath(body.next) }) : refused(outcome)
}
