import type { APIContext } from 'astro'

import { refused } from '#/lib/json'
import { passkeySignInOptions } from '#/server/auth/passkey-requests'

export async function POST({ cookies, locals, request }: APIContext): Promise<Response> {
	const outcome = await passkeySignInOptions({ cookies, request, secure: locals.secure })

	return outcome.ok ? Response.json(outcome.value) : refused(outcome)
}
