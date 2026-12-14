import { env } from 'bun'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { defineConfig, devices } from '@playwright/test'

const port = env.E2E_PORT ?? '4500'

/** The code the suite types on the setup page. The server otherwise makes one up and logs it. */
export const SETUP_CODE = 'e2e-setup-code'

/**
 * A server of its own for one spec file, on its own port. Every run starts it on an empty
 * database: the file's first step is the first-run setup.
 */
function server(offset: number) {
	const own = `${Number(port) + offset}`

	return {
		// A passkey belongs to a domain, and a browser only hands one out in a secure context.
		// `localhost` is both; `127.0.0.1` is no domain.
		origin: `http://localhost:${own}`,
		webServer: {
			command: 'bun ./src/start.ts',
			url: `http://127.0.0.1:${own}/healthz`,
			reuseExistingServer: false,
			stdout: 'pipe',
			stderr: 'pipe',
			env: {
				OCTARR_HOST: '127.0.0.1',
				OCTARR_PORT: own,
				OCTARR_DATA_DIR: mkdtempSync(join(tmpdir(), 'octarr-e2e-')),
				OCTARR_SETUP_TOKEN: SETUP_CODE,
			},
		},
	} as const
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
