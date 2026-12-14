import type { APIContext } from 'astro'

import { signOut } from '#/server/auth'

/* A post only: a link or an image on another page must not be able to sign anyone out. */
export function POST({ cookies, locals, redirect }: APIContext): Response {
	signOut(cookies, locals.session?.id ?? null)

	return redirect('/login', 303)
}
