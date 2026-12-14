import { env } from 'bun'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { defineConfig, devices } from '@playwright/test'

const port = env.E2E_PORT ?? '4500'

/** The code the suite types on the setup page. The server otherwise makes one up and logs it. */
export const SETUP_CODE = 'e2e-setup-code'

// Every run starts from an empty database: the suite's first step is the first-run setup
const dataDirectory = mkdtempSync(join(tmpdir(), 'octarr-e2e-'))

export default defineConfig({
	testDir: './tests/e2e',
	// The specs share one server and one database, and build on each other's state
	fullyParallel: false,
	workers: 1,
	forbidOnly: env.CI !== undefined,
	reporter: env.CI === undefined ? 'list' : [['list'], ['html', { open: 'never' }]],
	use: {
		baseURL: `http://127.0.0.1:${port}`,
		trace: 'retain-on-failure',
	},
	projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
	webServer: {
		command: 'bun ./src/start.ts',
		url: `http://127.0.0.1:${port}/healthz`,
		reuseExistingServer: false,
		stdout: 'pipe',
		stderr: 'pipe',
		env: {
			OCTARR_HOST: '127.0.0.1',
			OCTARR_PORT: port,
			OCTARR_DATA_DIR: dataDirectory,
			OCTARR_SETUP_TOKEN: SETUP_CODE,
		},
	},
})
