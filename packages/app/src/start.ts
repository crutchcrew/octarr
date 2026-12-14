import { env } from 'bun'
import { exit } from 'node:process'

import { invariant } from '@crutchcrew/invariant'

import { ENGINE_HEADER } from './server/engine'

// Process entry (`bun src/start.ts`): the Node adapter's standalone server, which reads HOST and PORT when it loads
env.HOST = env.OCTARR_HOST ?? env.HOST ?? '127.0.0.1'

env.PORT = env.OCTARR_PORT ?? env.PORT ?? '7575'

// A URL keeps the type checker away from a file that only exists after a build
await import(new URL('../dist/server/entry.mjs', import.meta.url).href)

// The app's own modules load with the first request. Making it here opens the database, runs the
// migrations and prints the setup code at boot, and a broken install stops now instead of at the
// first visitor.
const host = env.HOST === '0.0.0.0' || env.HOST === '::' ? '127.0.0.1' : env.HOST

// Behind the engine the app answers nobody without the engine's secret, this process included
const secret = env.OCTARR_ENGINE_SECRET

const response = await fetch(
	`http://${host.includes(':') ? `[${host}]` : host}:${env.PORT}/healthz`,
	{ headers: secret === undefined || secret === '' ? {} : { [ENGINE_HEADER]: secret } },
)

if (!response.ok) {
	invariant.error(
		`[start] The app failed its first request (${response.status}). See the error above.`,
	)
	exit(1)
}
