import { env } from 'bun'
import { exit } from 'node:process'

import { invariant } from '@crutchcrew/invariant'

// The one module of the app this file needs besides the build: an image ships the two with `dist`
import { ENGINE_HEADER, NO_ENGINE, readEngineSettings } from './server/engine'

// Process entry (`bun src/start.ts`), run by the engine as its web process. Started any other way
// there is nothing to answer for: the engine is where requests are authenticated.
const settings = readEngineSettings()

if (settings === null) {
	invariant.error(`[start] ${NO_ENGINE}`)
	exit(1)
}

// The Node adapter's standalone server reads HOST and PORT when it loads
env.HOST = env.OCTARR_HOST ?? env.HOST ?? '127.0.0.1'

env.PORT = env.OCTARR_PORT ?? env.PORT ?? '7576'

// A URL keeps the type checker away from a file that only exists after a build
await import(new URL('../dist/server/entry.mjs', import.meta.url).href)

// The app's own modules load with the first request. Making it here means a broken install stops
// now instead of at the first visitor.
const host = env.HOST === '0.0.0.0' || env.HOST === '::' ? '127.0.0.1' : env.HOST

// The app answers nobody without the engine's secret, this process included
const response = await fetch(
	`http://${host.includes(':') ? `[${host}]` : host}:${env.PORT}/healthz`,
	{ headers: { [ENGINE_HEADER]: settings.secret } },
)

if (!response.ok) {
	invariant.error(
		`[start] The app failed its first request (${response.status}). See the error above.`,
	)
	exit(1)
}
