/**
 * The engine binary the suite runs, and the apps the services, healer and downloads specs read:
 * their mocks, their config directories and the made-up keys they reach them with.
 */
import { env } from 'bun'
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { layOutFiles, outcomeMocks, outcomePaths } from './outcomes'

/** The suite's first port; every engine and mock takes one at an offset from it. */
export const port = env.E2E_PORT ?? '4500'

/**
 * The engine the suite runs through: the debug build (`cargo build` in `engine/`, which
 * `bun run e2e` does first), or the binary `E2E_ENGINE` names.
 */
function engineBinary(): string {
	const choice = env.E2E_ENGINE

	return choice === undefined || choice === '' || choice === '1'
		? fileURLToPath(new URL('../../../../engine/target/debug/octarr', import.meta.url))
		: resolve(choice)
}

export const engine = engineBinary()

/** Starts the mock apps the services spec configures, from the same build as the engine. */
export const mockBinary = join(dirname(engine), 'octarr-mock')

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

/**
 * What the healer spec's engine reads its apps from: the same mocks, in a config directory of
 * its own, and the secret its webhook takes. The secret is made up for the suite.
 */
export const HEALER = {
	dir: env.E2E_HEALER_DIR ?? '',
	webhookSecret: 'e2e-healer-webhook-secret-7c3a9e',
}

/** One `[[apps]]` table of a config file, its key named by `variable`. */
export function declared(kind: string, url: string, variable: string): string {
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

// The healer reads every app the mocks serve, from a directory no other spec changes
if (HEALER.dir === '') {
	HEALER.dir = mkdtempSync(join(tmpdir(), 'octarr-e2e-healer-'))
	env.E2E_HEALER_DIR = HEALER.dir

	const { ports } = SERVICES

	mkdirSync(join(HEALER.dir, 'config'))
	writeFileSync(
		join(HEALER.dir, 'config', 'apps.toml'),
		[
			declared('sonarr', `http://127.0.0.1:${ports.sonarr}`, 'SONARR_API_KEY'),
			declared('radarr', `http://127.0.0.1:${ports.radarr}`, 'RADARR_API_KEY'),
			declared('qbittorrent', `http://127.0.0.1:${ports.qbittorrent}`, 'QBITTORRENT_API_KEY'),
		].join('\n'),
	)
}

/**
 * What the healer incidents spec's engine reads its apps from: a Sonarr of its own, whose library
 * holds an episode overdue for a search so the first pass opens an incident, and the services
 * spec's Radarr and qBittorrent.
 */
export const HEALER_INCIDENTS = {
	dir: env.E2E_HEALER_INCIDENTS_DIR ?? '',
	ports: { sonarr: Number(port) + 56 },
}

if (HEALER_INCIDENTS.dir === '') {
	HEALER_INCIDENTS.dir = mkdtempSync(join(tmpdir(), 'octarr-e2e-healer-incidents-'))
	env.E2E_HEALER_INCIDENTS_DIR = HEALER_INCIDENTS.dir

	const sonarr = `127.0.0.1:${HEALER_INCIDENTS.ports.sonarr}`
	const { ports, keys } = SERVICES

	mkdirSync(join(HEALER_INCIDENTS.dir, 'config'))
	writeFileSync(
		join(HEALER_INCIDENTS.dir, 'mocks.json'),
		JSON.stringify({ sonarr: { listen: sonarr, apiKey: keys.SONARR_API_KEY, overdue: true } }),
	)
	writeFileSync(
		join(HEALER_INCIDENTS.dir, 'config', 'apps.toml'),
		[
			declared('sonarr', `http://${sonarr}`, 'SONARR_API_KEY'),
			declared('radarr', `http://127.0.0.1:${ports.radarr}`, 'RADARR_API_KEY'),
			declared('qbittorrent', `http://127.0.0.1:${ports.qbittorrent}`, 'QBITTORRENT_API_KEY'),
		].join('\n'),
	)
}

/**
 * What the downloads spec's engine reads its download clients from: a mock qBittorrent and a mock
 * Transmission, and a second Transmission whose port nothing listens on until the spec starts it.
 */
export const DOWNLOADS = {
	dir: env.E2E_DOWNLOADS_DIR ?? '',
	keys: {
		QBITTORRENT_API_KEY: 'e2e-downloads-qbittorrent-key-7c1e',
		TRANSMISSION_PASSWORD: 'e2e-downloads-transmission-password-3f9a',
	},
	user: 'octarr',
	/** The one transfer of the second Transmission, and its private tracker's key. */
	tracker: {
		hash: 'abcdef0123456789abcdef0123456789abcdef01',
		key: 'e2eTrackerKey7d3c9b1a5f20',
	},
	ports: {
		qbittorrent: Number(port) + 53,
		transmission: Number(port) + 54,
		spare: Number(port) + 55,
	},
	mockBinary,
}

/** A Transmission's `[[apps]]` table, its password named by `TRANSMISSION_PASSWORD`. */
export function transmissionApp(name: string, url: string): string {
	return `[[apps]]\nkind = "transmission"\nname = "${name}"\nurl = "${url}"\nusername = "${DOWNLOADS.user}"\npassword_env = "TRANSMISSION_PASSWORD"\n`
}

if (DOWNLOADS.dir === '') {
	DOWNLOADS.dir = mkdtempSync(join(tmpdir(), 'octarr-e2e-downloads-'))
	env.E2E_DOWNLOADS_DIR = DOWNLOADS.dir

	const { ports, keys } = DOWNLOADS

	const mocks = {
		qbittorrent: { listen: `127.0.0.1:${ports.qbittorrent}`, apiKey: keys.QBITTORRENT_API_KEY },
		transmission: {
			listen: `127.0.0.1:${ports.transmission}`,
			username: DOWNLOADS.user,
			password: keys.TRANSMISSION_PASSWORD,
		},
	}

	mkdirSync(join(DOWNLOADS.dir, 'config'))
	writeFileSync(join(DOWNLOADS.dir, 'mocks.json'), JSON.stringify(mocks))
	// The second Transmission holds one transfer from a private tracker, whose key is in the
	// announce address and in what the tracker said back
	const { key } = DOWNLOADS.tracker
	const announce = `https://tracker.example:8443/${key}/announce?passkey=${key}`

	const tracker = {
		announce,
		tier: 0,
		announce_state: 1,
		has_announced: true,
		last_announce_succeeded: false,
		last_announce_timed_out: false,
		last_announce_result: `Unregistered passkey ${key} for ${announce}`,
		seeder_count: -1,
		leecher_count: -1,
	}

	const torrent = { hash_string: DOWNLOADS.tracker.hash, name: 'Private Example', status: 6 }

	const spare = {
		listen: `127.0.0.1:${ports.spare}`,
		state: { torrents: [{ ...torrent, trackers: [tracker] }] },
	}

	writeFileSync(
		join(DOWNLOADS.dir, 'spare.json'),
		JSON.stringify({ transmission: { ...mocks.transmission, ...spare } }),
	)
	writeFileSync(
		join(DOWNLOADS.dir, 'config', 'torrents.toml'),
		[
			declared(
				'qbittorrent',
				`http://127.0.0.1:${ports.qbittorrent}`,
				'QBITTORRENT_API_KEY',
			).replace('name = "qbittorrent"', 'name = "torrents"'),
			transmissionApp('daemon', `http://127.0.0.1:${ports.transmission}`),
			transmissionApp('spare', `http://127.0.0.1:${ports.spare}`),
		].join('\n'),
	)
}

/**
 * What the healer outcomes spec's engine reads: a Sonarr, a qBittorrent and a request app of its
 * own, serving the invented library of `outcomes.ts`, and the files of its transfers on disk.
 */
const outcomesDir = env.E2E_OUTCOMES_DIR ?? ''

export const OUTCOMES = {
	dir: outcomesDir === '' ? mkdtempSync(join(tmpdir(), 'octarr-e2e-outcomes-')) : outcomesDir,
	keys: {
		SONARR_API_KEY: 'e2e-outcomes-sonarr-key-4e8b',
		QBITTORRENT_API_KEY: 'e2e-outcomes-qbittorrent-key-1d6f',
		SEERR_API_KEY: 'e2e-outcomes-seerr-key-8a2c',
	},
	ports: { sonarr: Number(port) + 63, qbittorrent: Number(port) + 64, seerr: Number(port) + 65 },
}

/** The healer's path maps, to the files under the outcomes spec's directory. */
export const OUTCOME_PATHS = outcomePaths(join(OUTCOMES.dir, 'files'))

if (outcomesDir === '') {
	env.E2E_OUTCOMES_DIR = OUTCOMES.dir

	const { ports, keys } = OUTCOMES

	const state = outcomeMocks()

	const mocks = {
		sonarr: {
			listen: `127.0.0.1:${ports.sonarr}`,
			apiKey: keys.SONARR_API_KEY,
			state: state.sonarr,
		},
		qbittorrent: {
			listen: `127.0.0.1:${ports.qbittorrent}`,
			apiKey: keys.QBITTORRENT_API_KEY,
			state: state.qbittorrent,
		},
		seerr: { listen: `127.0.0.1:${ports.seerr}`, apiKey: keys.SEERR_API_KEY, state: state.seerr },
	}

	mkdirSync(join(OUTCOMES.dir, 'config'))
	writeFileSync(join(OUTCOMES.dir, 'mocks.json'), JSON.stringify(mocks))
	writeFileSync(
		join(OUTCOMES.dir, 'config', 'apps.toml'),
		[
			declared('sonarr', `http://127.0.0.1:${ports.sonarr}`, 'SONARR_API_KEY'),
			declared('qbittorrent', `http://127.0.0.1:${ports.qbittorrent}`, 'QBITTORRENT_API_KEY'),
			declared('seerr', `http://127.0.0.1:${ports.seerr}`, 'SEERR_API_KEY'),
		].join('\n'),
	)
	layOutFiles(join(OUTCOMES.dir, 'files'))
}
