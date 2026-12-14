import { env } from 'bun'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { defineConfig, devices } from '@playwright/test'

const port = env.E2E_PORT ?? '4500'

/** The code the suite types on the setup page. The server otherwise makes one up and logs it. */
export const SETUP_CODE = 'e2e-setup-code'

/**
 * The engine to put in front of the app, or undefined to run the app alone. `E2E_ENGINE=1` uses
 * the debug build (`cargo build` in `engine/`), any other value is the path of the binary.
 */
function engineBinary(): string | undefined {
	const choice = env.E2E_ENGINE

	if (choice === undefined || choice === '' || choice === '0') {
		return undefined
	}

	return choice === '1'
		? fileURLToPath(new URL('../../engine/target/debug/octarr', import.meta.url))
		: resolve(choice)
}

const engine = engineBinary()

/**
 * A server of its own for one spec file, on its own port. Every run starts it on an empty
 * database: the file's first step is the first-run setup.
 */
function server(offset: number) {
	const own = `${Number(port) + offset}`

	const settings = {
		OCTARR_HOST: '127.0.0.1',
		OCTARR_PORT: own,
		OCTARR_DATA_DIR: mkdtempSync(join(tmpdir(), 'octarr-e2e-')),
		OCTARR_SETUP_TOKEN: SETUP_CODE,
	}

	const shared = { reuseExistingServer: false, stdout: 'pipe', stderr: 'pipe' } as const

	return {
		// A passkey belongs to a domain, and a browser only hands one out in a secure context.
		// `localhost` is both; `127.0.0.1` is no domain.
		origin: `http://localhost:${own}`,
		webServer:
			engine === undefined
				? {
						...shared,
						command: 'bun ./src/start.ts',
						url: `http://127.0.0.1:${own}/healthz`,
						env: settings,
					}
				: {
						...shared,
						// The engine listens on the suite's port and runs the app behind it, from this
						// directory, on a port of its own
						command: `"${engine}"`,
						// The engine is healthy before the app answers; ready is when it does
						url: `http://127.0.0.1:${own}/readyz`,
						// The engine stops the app when it is asked to stop, not when it is killed
						gracefulShutdown: { signal: 'SIGTERM', timeout: 30_000 } as const,
						env: { ...settings, OCTARR_WEB_PORT: `${Number(own) + 100}` },
					},
	}
}

const accounts = server(0)

const passkeys = server(1)

export default defineConfig({
	testDir: './tests/e2e',
	// The specs of a file share one server and one database, and build on each other's state
	fullyParallel: false,
	workers: 1,
	forbidOnly: env.CI !== undefined,
	reporter: env.CI === undefined ? 'list' : [['list'], ['html', { open: 'never' }]],
	use: { trace: 'retain-on-failure' },
	projects: [
		{
			name: 'accounts',
			testIgnore: 'passkeys.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: accounts.origin },
		},
		{
			name: 'passkeys',
			testMatch: 'passkeys.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: passkeys.origin },
		},
	],
	webServer: [accounts.webServer, passkeys.webServer],
})
