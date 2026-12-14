import type { APIContext } from 'astro'

import { field } from '#/lib/form'
import { refused, SIGNED_OUT } from '#/lib/json'
import { forgetPasskey } from '#/server/auth/passkey-requests'

/* A form post, so a passkey can be removed without JavaScript. */
export async function POST({ locals, redirect, request }: APIContext): Promise<Response> {
	const { session } = locals

	// The middleware only lets signed-in people this far; this narrows the type for the code below
	if (!session) {
		return refused(SIGNED_OUT)
	}

	const form = await request.formData()

	forgetPasskey(session, field(form, 'id'))

	return redirect('/settings/account', 303)
}
