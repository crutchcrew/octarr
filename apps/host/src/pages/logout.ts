import { engine, moved } from '@octarr/core/server/engine'
import type { APIContext } from 'astro'

/* A post only: a link or an image on another page must not be able to sign anyone out. */
export async function POST({ request }: APIContext): Promise<Response> {
	const outcome = await engine().signOut(request)

	return outcome.ok
		? moved(outcome)
		: new Response(`${outcome.message}\n`, { status: outcome.status })
}
