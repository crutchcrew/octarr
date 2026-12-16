/**
 * The mock apps of the specs that change them behind octarr's back, each spec's own so that what
 * one changes is never what another counts.
 */

import { env } from 'bun'
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { declared, port, SERVICES, transmissionApp } from './apps'

/**
 * What the downloads actions spec's engine reads its clients from: a mock qBittorrent and a mock
 * Transmission of its own, so what it pauses, moves and removes is never what the downloads spec
 * counts.
 */
export const DOWNLOAD_ACTIONS = {
	dir: env.E2E_DOWNLOAD_ACTIONS_DIR ?? '',
	keys: {
		QBITTORRENT_API_KEY: 'e2e-actions-qbittorrent-key-4b8d',
		TRANSMISSION_PASSWORD: 'e2e-actions-transmission-password-6e2c',
	},
	user: 'octarr',
	ports: { qbittorrent: Number(port) + 58, transmission: Number(port) + 59 },
}

if (DOWNLOAD_ACTIONS.dir === '') {
	DOWNLOAD_ACTIONS.dir = mkdtempSync(join(tmpdir(), 'octarr-e2e-download-actions-'))
	env.E2E_DOWNLOAD_ACTIONS_DIR = DOWNLOAD_ACTIONS.dir

	const { ports, keys, user } = DOWNLOAD_ACTIONS

	const mocks = {
		qbittorrent: { listen: `127.0.0.1:${ports.qbittorrent}`, apiKey: keys.QBITTORRENT_API_KEY },
		transmission: {
			listen: `127.0.0.1:${ports.transmission}`,
			username: user,
			password: keys.TRANSMISSION_PASSWORD,
		},
	}

	mkdirSync(join(DOWNLOAD_ACTIONS.dir, 'config'))
	writeFileSync(join(DOWNLOAD_ACTIONS.dir, 'mocks.json'), JSON.stringify(mocks))
	writeFileSync(
		join(DOWNLOAD_ACTIONS.dir, 'config', 'torrents.toml'),
		[
			declared(
				'qbittorrent',
				`http://127.0.0.1:${ports.qbittorrent}`,
				'QBITTORRENT_API_KEY',
			).replace('name = "qbittorrent"', 'name = "torrents"'),
			transmissionApp('daemon', `http://127.0.0.1:${ports.transmission}`),
		].join('\n'),
	)
}

/**
 * What the desired-state and apps specs' engines read: Sonarr, Radarr and qBittorrent mocks of
 * their own, since the desired-state spec changes one of them behind octarr's back, and a desired
 * state that only reports.
 */
export const DESIRED = {
	dir: env.E2E_DESIRED_DIR ?? '',
	ports: { sonarr: Number(port) + 60, radarr: Number(port) + 61, qbittorrent: Number(port) + 62 },
	/** The desired state the healer loads: one report-only setting. */
	document: '[sonarr]\nrecycle_bin_cleanup_days = { enforce = false, want = 7 }\n',
}

if (DESIRED.dir === '') {
	DESIRED.dir = mkdtempSync(join(tmpdir(), 'octarr-e2e-desired-'))
	env.E2E_DESIRED_DIR = DESIRED.dir

	const { ports } = DESIRED
	const { keys } = SERVICES

	const mocks = {
		sonarr: { listen: `127.0.0.1:${ports.sonarr}`, apiKey: keys.SONARR_API_KEY },
		radarr: { listen: `127.0.0.1:${ports.radarr}`, apiKey: keys.RADARR_API_KEY },
		qbittorrent: { listen: `127.0.0.1:${ports.qbittorrent}`, apiKey: keys.QBITTORRENT_API_KEY },
	}

	mkdirSync(join(DESIRED.dir, 'config'))
	writeFileSync(join(DESIRED.dir, 'mocks.json'), JSON.stringify(mocks))
	writeFileSync(join(DESIRED.dir, 'desired.toml'), DESIRED.document)
	writeFileSync(
		join(DESIRED.dir, 'config', 'apps.toml'),
		[
			declared('sonarr', `http://127.0.0.1:${ports.sonarr}`, 'SONARR_API_KEY'),
			declared('radarr', `http://127.0.0.1:${ports.radarr}`, 'RADARR_API_KEY'),
			declared('qbittorrent', `http://127.0.0.1:${ports.qbittorrent}`, 'QBITTORRENT_API_KEY'),
		].join('\n'),
	)
}
