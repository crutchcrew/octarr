import { env } from 'bun'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { defineConfig, devices } from '@playwright/test'

import {
	DOWNLOADS,
	engine,
	HEALER,
	HEALER_INCIDENTS,
	mockBinary,
	OUTCOME_PATHS,
	OUTCOMES,
	port,
	SERVICES,
} from './tests/e2e/apps'
import { DESIRED, DOWNLOAD_ACTIONS } from './tests/e2e/changed-apps'
import { LIBRARY } from './tests/e2e/library'

/** The code the suite types on the setup page. The server otherwise makes one up and logs it. */
export const SETUP_CODE = 'e2e-setup-code'

/**
 * An engine of its own for one spec file, on its own port, with the built app behind it. Every
 * run starts it on an empty database: the file's first step is the first-run setup.
 */
function server(offset: number, more: Record<string, string> = {}) {
	const own = `${Number(port) + offset}`

	const settings = {
		OCTARR_HOST: '127.0.0.1',
		OCTARR_PORT: own,
		OCTARR_DATA_DIR: mkdtempSync(join(tmpdir(), 'octarr-e2e-')),
		OCTARR_SETUP_TOKEN: SETUP_CODE,
	}

	return {
		// A passkey belongs to a domain, and a browser only hands one out in a secure context.
		// `localhost` is both; `127.0.0.1` is no domain.
		origin: `http://localhost:${own}`,
		webServer: {
			reuseExistingServer: false,
			stdout: 'pipe',
			stderr: 'pipe',
			// The engine listens on the suite's port and runs the app behind it, from this
			// directory, on a port of its own
			command: `"${engine}"`,
			// The engine is healthy before the app answers; ready is when it does
			url: `http://127.0.0.1:${own}/readyz`,
			// The engine stops the app when it is asked to stop, not when it is killed
			gracefulShutdown: { signal: 'SIGTERM', timeout: 30_000 },
			env: { ...settings, ...more, OCTARR_WEB_PORT: `${Number(own) + 100}` },
		} as const,
	}
}

const accounts = server(0)

const passkeys = server(1)

const paths = server(2)

const events = server(3)

const tokens = server(4)

const policy = server(5)

const services = server(6, { OCTARR_CONFIG_DIR: join(SERVICES.dir, 'config'), ...SERVICES.keys })

const downloads = server(7, {
	OCTARR_CONFIG_DIR: join(DOWNLOADS.dir, 'config'),
	...DOWNLOADS.keys,
})

/** The mock download clients of the downloads spec, up before its engine. */
const downloadMocks = {
	reuseExistingServer: false,
	stdout: 'pipe',
	stderr: 'pipe',
	command: `"${mockBinary}" "${join(DOWNLOADS.dir, 'mocks.json')}"`,
	port: DOWNLOADS.ports.transmission,
} as const

const healer = server(8, {
	OCTARR_CONFIG_DIR: join(HEALER.dir, 'config'),
	OCTARR_HEALER_WEBHOOK_SECRET: HEALER.webhookSecret,
	...SERVICES.keys,
})

// The healer's incidents, explanations and completeness report, with a Sonarr of their own that
// holds an overdue episode and a database of their own, so the read token made there is the
// file's alone
const healerIncidents = server(10, {
	OCTARR_CONFIG_DIR: join(HEALER_INCIDENTS.dir, 'config'),
	OCTARR_HEALER_WEBHOOK_SECRET: HEALER.webhookSecret,
	...SERVICES.keys,
})

/** The Sonarr of the healer incidents spec, up before its engine. */
const healerIncidentMocks = {
	reuseExistingServer: false,
	stdout: 'pipe',
	stderr: 'pipe',
	command: `"${mockBinary}" "${join(HEALER_INCIDENTS.dir, 'mocks.json')}"`,
	port: HEALER_INCIDENTS.ports.sonarr,
} as const

// The head's own rehearsal playbooks, which act on nothing outside the engine, give the action
// kernel something to run without an app
const actions = server(9, { OCTARR_ACTIONS_REHEARSAL: '1' })

const downloadActions = server(11, {
	OCTARR_CONFIG_DIR: join(DOWNLOAD_ACTIONS.dir, 'config'),
	...DOWNLOAD_ACTIONS.keys,
})

/** The mock download clients the downloads actions spec changes, up before its engine. */
const downloadActionMocks = {
	reuseExistingServer: false,
	stdout: 'pipe',
	stderr: 'pipe',
	command: `"${mockBinary}" "${join(DOWNLOAD_ACTIONS.dir, 'mocks.json')}"`,
	port: DOWNLOAD_ACTIONS.ports.transmission,
} as const

// The healer's import playbooks act on the rehearsal's arr, in memory, beside the mock apps
const mapping = server(12, {
	OCTARR_CONFIG_DIR: join(HEALER.dir, 'config'),
	OCTARR_HEALER_IMPORT_REHEARSAL: '1',
	...SERVICES.keys,
})

/** The settings of an engine that reads the desired-state spec's own mocks. */
const desiredSettings = {
	OCTARR_CONFIG_DIR: join(DESIRED.dir, 'config'),
	OCTARR_HEALER_DESIRED: join(DESIRED.dir, 'desired.toml'),
	...SERVICES.keys,
}

const desired = server(13, desiredSettings)

const apps = server(14, desiredSettings)

// No config directory: its apps are the ones the spec adds on the Apps page
const savedApps = server(16)

/** The desired-state spec's mock apps, which it changes behind octarr's back. */
const desiredMocks = {
	reuseExistingServer: false,
	stdout: 'pipe',
	stderr: 'pipe',
	command: `"${mockBinary}" "${join(DESIRED.dir, 'mocks.json')}"`,
	port: DESIRED.ports.qbittorrent,
} as const

/** The healer outcomes spec's own mock apps, up before its engine. */
const outcomeMocks = {
	reuseExistingServer: false,
	stdout: 'pipe',
	stderr: 'pipe',
	command: `"${mockBinary}" "${join(OUTCOMES.dir, 'mocks.json')}"`,
	port: OUTCOMES.ports.seerr,
} as const

// The healer follows a request, prepares a merge and finds a transfer a pack replaced, reading
// the transfers' files on disk through its path maps
const outcomes = server(15, {
	OCTARR_CONFIG_DIR: join(OUTCOMES.dir, 'config'),
	...OUTCOMES.keys,
	...OUTCOME_PATHS,
})

// The library on Home, of movies and shows in every state, with downloads under way
const library = server(17, { OCTARR_CONFIG_DIR: join(LIBRARY.dir, 'config'), ...LIBRARY.keys })

/** The library spec's own mock apps, up before its engine. */
const libraryMocks = {
	reuseExistingServer: false,
	stdout: 'pipe',
	stderr: 'pipe',
	command: `"${mockBinary}" "${join(LIBRARY.dir, 'mocks.json')}"`,
	port: LIBRARY.ports.radarr,
} as const

/** The mock apps, up before the engines that read them. */
const mocks = {
	reuseExistingServer: false,
	stdout: 'pipe',
	stderr: 'pipe',
	command: `"${mockBinary}" "${join(SERVICES.dir, 'mocks.json')}"`,
	port: SERVICES.ports.qbittorrent,
} as const

/** One spec file, run in Chrome against the engine started for it. */
function project(name: string, file: string, at: { origin: string }) {
	return { name, testMatch: file, use: { ...devices['Desktop Chrome'], baseURL: at.origin } }
}

export default defineConfig({
	testDir: './tests/e2e',
	// The specs of a file share one server and one database, and build on each other's state
	fullyParallel: false,
	workers: 1,
	forbidOnly: env.CI !== undefined,
	reporter: env.CI === undefined ? 'list' : [['list'], ['html', { open: 'never' }]],
	use: { trace: 'retain-on-failure' },
	projects: [
		project('accounts', 'auth.spec.ts', accounts),
		project('passkeys', 'passkeys.spec.ts', passkeys),
		project('paths', 'paths.spec.ts', paths),
		project('events', 'events.spec.ts', events),
		project('tokens', 'tokens.spec.ts', tokens),
		project('policy', 'policy.spec.ts', policy),
		project('services', 'services.spec.ts', services),
		project('downloads', 'downloads.spec.ts', downloads),
		project('healer', 'healer.spec.ts', healer),
		project('healer-incidents', 'healer-incidents.spec.ts', healerIncidents),
		project('outcomes', 'healer-outcomes.spec.ts', outcomes),
		project('actions', 'actions.spec.ts', actions),
		project('download-actions', 'downloads-actions.spec.ts', downloadActions),
		project('healer-mapping', 'healer-mapping.spec.ts', mapping),
		project('desired', 'healer-desired.spec.ts', desired),
		project('apps', 'apps.spec.ts', apps),
		project('saved-apps', 'saved-apps.spec.ts', savedApps),
		project('library', 'library.spec.ts', library),
	],
	webServer: [
		accounts.webServer,
		passkeys.webServer,
		paths.webServer,
		events.webServer,
		tokens.webServer,
		policy.webServer,
		mocks,
		services.webServer,
		downloadMocks,
		downloads.webServer,
		healer.webServer,
		healerIncidentMocks,
		healerIncidents.webServer,
		actions.webServer,
		downloadActionMocks,
		downloadActions.webServer,
		mapping.webServer,
		desiredMocks,
		desired.webServer,
		apps.webServer,
		savedApps.webServer,
		outcomeMocks,
		outcomes.webServer,
		libraryMocks,
		library.webServer,
	],
})
