import type { APIContext } from 'astro'

import { refused, SIGNED_OUT } from '#/lib/json'
import { passkeyRegistrationOptions } from '#/server/auth/passkey-requests'

export async function POST({ cookies, locals, request }: APIContext): Promise<Response> {
	const { session } = locals

	// The middleware only lets signed-in people this far; this narrows the type for the code below
	if (!session) {
		return refused(SIGNED_OUT)
	}

	const outcome = await passkeyRegistrationOptions(
		{ cookies, request, secure: locals.secure },
		session,
	)

	return outcome.ok ? Response.json(outcome.value) : refused(outcome)
}
