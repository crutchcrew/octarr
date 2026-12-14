import type { APIContext } from 'astro'

import { MALFORMED, readJson, refused, SIGNED_OUT } from '#/lib/json'
import { RegistrationBody } from '#/lib/passkey-json'
import { registerPasskey } from '#/server/auth/passkey-requests'

export async function POST({ cookies, locals, request }: APIContext): Promise<Response> {
	const { session } = locals

	// The middleware only lets signed-in people this far; this narrows the type for the code below
	if (!session) {
		return refused(SIGNED_OUT)
	}

	const body = await readJson(request, RegistrationBody)

	if (body === null) {
		return refused(MALFORMED)
	}

	const outcome = await registerPasskey(
		{ cookies, request, secure: locals.secure },
		{ session, response: body.response, name: body.name },
	)

	return outcome.ok ? Response.json({}) : refused(outcome)
}
