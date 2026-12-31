import { env } from 'bun'
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { declared, port } from './apps'
import { qbittorrent, radarr, sonarr } from './library-records'

const given = env.E2E_LIBRARY_DIR ?? ''

/** What the library spec's engine reads its apps from, and what it reaches them with. */
export const LIBRARY = {
	dir: given === '' ? mkdtempSync(join(tmpdir(), 'octarr-e2e-library-')) : given,
	keys: {
		SONARR_API_KEY: 'e2e-library-sonarr-key-6f2d',
		RADARR_API_KEY: 'e2e-library-radarr-key-3c9a',
		QBITTORRENT_API_KEY: 'e2e-library-qbittorrent-key-7b1e',
	},
	ports: { sonarr: Number(port) + 66, radarr: Number(port) + 67, qbittorrent: Number(port) + 68 },
}

if (given === '') {
	env.E2E_LIBRARY_DIR = LIBRARY.dir

	const { ports, keys } = LIBRARY

	const mocks = {
		sonarr: {
			listen: `127.0.0.1:${ports.sonarr}`,
			apiKey: keys.SONARR_API_KEY,
			state: sonarr(),
		},
		radarr: {
			listen: `127.0.0.1:${ports.radarr}`,
			apiKey: keys.RADARR_API_KEY,
			state: radarr(),
		},
		qbittorrent: {
			listen: `127.0.0.1:${ports.qbittorrent}`,
			apiKey: keys.QBITTORRENT_API_KEY,
			state: qbittorrent(),
		},
	}

	mkdirSync(join(LIBRARY.dir, 'config'))
	writeFileSync(join(LIBRARY.dir, 'mocks.json'), JSON.stringify(mocks))
	writeFileSync(
		join(LIBRARY.dir, 'config', 'apps.toml'),
		[
			declared('sonarr', `http://127.0.0.1:${ports.sonarr}`, 'SONARR_API_KEY'),
			declared('radarr', `http://127.0.0.1:${ports.radarr}`, 'RADARR_API_KEY'),
			declared('qbittorrent', `http://127.0.0.1:${ports.qbittorrent}`, 'QBITTORRENT_API_KEY'),
		].join('\n'),
	)
}
