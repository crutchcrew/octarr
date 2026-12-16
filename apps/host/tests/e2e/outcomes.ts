/**
 * The invented library the healer outcomes spec's engine reads, written once by the runner: a
 * Sonarr with a series, an older entry of it removed upstream that holds its missing episodes,
 * and a second series a season pack filled; a qBittorrent with the pack and a single episode it
 * replaced; and a request app with one request. The pack's files are on disk, hardlinked into
 * the library as an arr imports them, so the healer can tell which transfer the library needs.
 */
import { linkSync, mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

import { libraryPath, OUTCOMES_FIXTURE, sonarr, type SonarrMock } from './outcome-library'

/** The name of episode `number` in the pack. */
function packFile(number: number): string {
	return `Harbor.Lights.S01E${`${number}`.padStart(2, '0')}.1080p.WEB.mkv`
}

/** A torrent of `files` saved under `/downloads`, finished ten days ago. */
function finished(id: string, name: string, files: [string, number][]) {
	const completed = Math.floor(Date.now() / 1000) - 10 * 24 * 60 * 60

	const size = files.reduce((sum, [, bytes]) => sum + bytes, 0)

	return {
		hash: id,
		name,
		state: 'stalledUP',
		progress: 1,
		size,
		downloaded: size,
		uploaded: size,
		eta: 8_640_000,
		ratio: 1,
		save_path: '/downloads',
		added_on: completed - 3600,
		completion_on: completed,
		private: false,
		files: files.map(([file, bytes]) => ({
			name: file,
			size: bytes,
			progress: 1,
			priority: 1,
		})),
	}
}

/** What the mock qBittorrent serves, in the shape of its state. */
interface QBittorrentMock {
	version: string
	webapi_version: string
	torrents: object[]
	categories: string[]
	connection_status: string
}

function qbittorrent(): QBittorrentMock {
	const { pack, single, packHash, singleHash, size } = OUTCOMES_FIXTURE

	return {
		version: 'v5.2.4',
		webapi_version: '2.15.1',
		torrents: [
			finished(
				packHash,
				pack,
				[1, 2, 3].map((number) => [`${pack}/${packFile(number)}`, size]),
			),
			finished(singleHash, single, [[`${single}/${single}.mkv`, size * 2]]),
		],
		categories: [],
		connection_status: 'connected',
	}
}

/** What the mock request app serves, in the shape of its state. */
interface SeerrMock {
	version: string
	media: object[]
	requests: object[]
}

function seerr(): SeerrMock {
	const media = {
		downloadStatus: [],
		downloadStatus4k: [],
		id: 1,
		mediaType: 'tv',
		tmdbId: 7001,
		// The survivor's id in Sonarr's numbering, which is how the request finds its series
		tvdbId: 900_001,
		imdbId: 'tt0007001',
		status: 3,
		status4k: 1,
		createdAt: '2024-01-05T10:00:00.000Z',
		updatedAt: '2024-01-05T10:30:00.000Z',
		lastSeasonChange: '2024-01-05T10:00:00.000Z',
		mediaAddedAt: null,
		serviceId: 0,
		serviceId4k: null,
		externalServiceId: 101,
		externalServiceId4k: null,
		externalServiceSlug: 'example-title-7001',
		externalServiceSlug4k: null,
		ratingKey: null,
		ratingKey4k: null,
		jellyfinMediaId: null,
		jellyfinMediaId4k: null,
		seasons: [],
		serviceUrl: 'http://arr.example/title/example-title-7001',
	}

	const asker = {
		permissions: 32,
		id: 2,
		email: 'someone@mail.example',
		plexUsername: null,
		jellyfinUsername: 'someone',
		username: null,
		recoveryLinkExpirationDate: null,
		userType: 3,
		plexId: null,
		jellyfinUserId: '00000000000000000000000000000002',
		avatar: '/avatarproxy/00000000000000000000000000000002',
		avatarETag: null,
		avatarVersion: null,
		movieQuotaLimit: null,
		movieQuotaDays: null,
		tvQuotaLimit: null,
		tvQuotaDays: null,
		createdAt: '2024-01-01T00:00:00.000Z',
		updatedAt: '2024-01-01T00:00:00.000Z',
		requestCount: 1,
		displayName: 'someone',
		warnings: [],
	}

	const request = {
		id: OUTCOMES_FIXTURE.request,
		status: 2,
		createdAt: '2024-01-05T10:00:00.000Z',
		updatedAt: '2024-01-05T10:30:00.000Z',
		type: 'tv',
		is4k: false,
		serverId: 0,
		profileId: 1,
		rootFolder: '/tv',
		languageProfileId: null,
		tags: [],
		isAutoRequest: false,
		ignoreQuota: false,
		media,
		seasons: [],
		modifiedBy: null,
		requestedBy: asker,
		seasonCount: 0,
		profileName: 'Example Profile',
		canRemove: true,
	}

	return { version: '3.5.2', media: [media], requests: [request] }
}

/** Writes a file of `bytes` bytes, its folders first. */
function write(path: string, bytes: number): void {
	mkdirSync(join(path, '..'), { recursive: true })
	writeFileSync(path, new Uint8Array(bytes).fill(7))
}

/**
 * Writes the files on disk under `root`, once, before the engine starts: the pack's files in the
 * downloads and hardlinked into the library, and the single episode alone in the downloads.
 */
export function layOutFiles(root: string): void {
	const { pack, single, filled, size } = OUTCOMES_FIXTURE

	for (const number of [1, 2, 3]) {
		const downloaded = join(root, 'downloads', pack, packFile(number))

		write(downloaded, size)

		const imported = join(root, libraryPath(filled, number))

		mkdirSync(join(imported, '..'), { recursive: true })
		linkSync(downloaded, imported)
	}

	write(join(root, 'downloads', single, `${single}.mkv`), size * 2)
}

/** Every mock app's state, keyed by the mock binary's names. */
export interface OutcomeMocks {
	sonarr: SonarrMock
	qbittorrent: QBittorrentMock
	seerr: SeerrMock
}

/** The mocks' state, each app's own shape. */
export function outcomeMocks(): OutcomeMocks {
	return { sonarr: sonarr(), qbittorrent: qbittorrent(), seerr: seerr() }
}

/** The healer's settings that map the apps' paths to this machine's. */
export interface HealerPaths {
	OCTARR_HEALER_DOWNLOAD_PATHS: string
	OCTARR_HEALER_LIBRARY_PATHS: string
}

/** The healer's path maps that find the files under `root`. */
export function outcomePaths(root: string): HealerPaths {
	return {
		OCTARR_HEALER_DOWNLOAD_PATHS: `/downloads=${join(root, 'downloads')}`,
		OCTARR_HEALER_LIBRARY_PATHS: `/tv=${join(root, 'tv')}`,
	}
}
