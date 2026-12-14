import { env } from 'bun'
import { join, resolve } from 'node:path'

import { trustEntryProblem } from './client-address'

/** An empty value counts as unset, so `OCTARR_X=` in an env file means "use the default". */
function read(name: string): string | undefined {
	const value = env[name]

	return value === undefined || value === '' ? undefined : value
}

function fail(name: string, problem: string): never {
	throw new Error(`Invalid configuration:\n${name}: ${problem}`)
}

/** The origin browsers use to reach octarr, for when a proxy in front changes the scheme or host. */
function readPublicOrigin(): string | undefined {
	const value = read('OCTARR_PUBLIC_ORIGIN')

	if (value === undefined) {
		return undefined
	}

	if (!URL.canParse(value)) {
		fail('OCTARR_PUBLIC_ORIGIN', `"${value}" is not a URL`)
	}

	const url = new URL(value)

	if (url.protocol !== 'http:' && url.protocol !== 'https:') {
		fail('OCTARR_PUBLIC_ORIGIN', `"${value}" must start with http:// or https://`)
	}

	return url.origin
}

/** The addresses and networks of the proxies in front of octarr, whose `X-Forwarded-For` is believed. */
function readTrustProxy(): string[] {
	const entries = (read('OCTARR_TRUST_PROXY') ?? '')
		.split(',')
		.map((entry) => entry.trim())
		.filter(Boolean)

	for (const entry of entries) {
		const problem = trustEntryProblem(entry)

		if (problem !== null) {
			fail('OCTARR_TRUST_PROXY', problem)
		}
	}

	return entries
}

const dataDirectory = resolve(read('OCTARR_DATA_DIR') ?? 'data')

export const config = {
	dataDirectory,
	databasePath: read('OCTARR_DATABASE_PATH') ?? join(dataDirectory, 'octarr.db'),
	publicOrigin: readPublicOrigin(),
	trustProxy: readTrustProxy(),
	/** Replaces the setup code that is otherwise made up at boot and printed to the log. */
	setupToken: read('OCTARR_SETUP_TOKEN'),
	/**
	 * Set by the engine when it runs the app as its web process: the secret every request must
	 * carry. Unset when the app runs on its own.
	 */
	engineSecret: read('OCTARR_ENGINE_SECRET'),
}
