import { env } from 'bun'
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { defineConfig, devices } from '@playwright/test'

const port = env.E2E_PORT ?? '4500'

/** The code the suite types on the setup page. The server otherwise makes one up and logs it. */
export const SETUP_CODE = 'e2e-setup-code'

/**
 * The engine the suite runs through: the debug build (`cargo build` in `engine/`, which
 * `bun run e2e` does first), or the binary `E2E_ENGINE` names.
 */
function engineBinary(): string {
	const choice = env.E2E_ENGINE

	return choice === undefined || choice === '' || choice === '1'
		? fileURLToPath(new URL('../../engine/target/debug/octarr', import.meta.url))
		: resolve(choice)
}

const engine = engineBinary()

/** Starts the mock apps the services spec configures, from the same build as the engine. */
const mockBinary = join(dirname(engine), 'octarr-mock')

/**
 * What the services spec's engine reads its apps from, and what it reaches them with. The keys
 * are made up for the suite, so the spec can look for them where they must not be.
 */
export const SERVICES = {
	dir: env.E2E_SERVICES_DIR ?? '',
	keys: {
		SONARR_API_KEY: 'e2e-sonarr-key-5d1c',
		RADARR_API_KEY: 'e2e-radarr-key-9b7e',
		QBITTORRENT_API_KEY: 'e2e-qbittorrent-key-2a4f',
	},
	ports: { sonarr: Number(port) + 50, radarr: Number(port) + 51, qbittorrent: Number(port) + 52 },
}

/** One `[[apps]]` table of a config file, its key named by `variable`. */
function declared(kind: string, url: string, variable: string): string {
	return `[[apps]]\nkind = "${kind}"\nname = "${kind}"\nurl = "${url}"\nkey_env = "${variable}"\n`
}

// The runner writes the mocks and the config directory once; the workers it starts inherit
// where they are, so the spec changes the files the engine reads
if (SERVICES.dir === '') {
	SERVICES.dir = mkdtempSync(join(tmpdir(), 'octarr-e2e-services-'))
	env.E2E_SERVICES_DIR = SERVICES.dir

	const { ports, keys } = SERVICES

	const mocks = {
		sonarr: { listen: `127.0.0.1:${ports.sonarr}`, apiKey: keys.SONARR_API_KEY },
		radarr: { listen: `127.0.0.1:${ports.radarr}`, apiKey: keys.RADARR_API_KEY },
		qbittorrent: { listen: `127.0.0.1:${ports.qbittorrent}`, apiKey: keys.QBITTORRENT_API_KEY },
	}

	mkdirSync(join(SERVICES.dir, 'config'))
	writeFileSync(join(SERVICES.dir, 'mocks.json'), JSON.stringify(mocks))
	writeFileSync(
		join(SERVICES.dir, 'config', 'media.toml'),
		[
			declared('sonarr', `http://127.0.0.1:${ports.sonarr}`, 'SONARR_API_KEY'),
			declared('radarr', `http://127.0.0.1:${ports.radarr}`, 'RADARR_API_KEY'),
		].join('\n'),
	)
	writeFileSync(
		join(SERVICES.dir, 'config', 'torrents.toml'),
		declared('qbittorrent', `http://127.0.0.1:${ports.qbittorrent}`, 'QBITTORRENT_API_KEY'),
	)
}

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

/** The mock apps, up before the engine that reads them. */
const mocks = {
	reuseExistingServer: false,
	stdout: 'pipe',
	stderr: 'pipe',
	command: `"${mockBinary}" "${join(SERVICES.dir, 'mocks.json')}"`,
	port: SERVICES.ports.qbittorrent,
} as const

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
			testMatch: 'auth.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: accounts.origin },
		},
		{
			name: 'passkeys',
			testMatch: 'passkeys.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: passkeys.origin },
		},
		{
			name: 'paths',
			testMatch: 'paths.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: paths.origin },
		},
		{
			name: 'events',
			testMatch: 'events.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: events.origin },
		},
		{
			name: 'tokens',
			testMatch: 'tokens.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: tokens.origin },
		},
		{
			name: 'policy',
			testMatch: 'policy.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: policy.origin },
		},
		{
			name: 'services',
			testMatch: 'services.spec.ts',
			use: { ...devices['Desktop Chrome'], baseURL: services.origin },
		},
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
	],
})
