/**
 * The invented library the library spec's mock apps hold: movies and shows in every state Home
 * can show, with the downloads some of them wait for. Every name and number is made up, and a
 * record holds only the fields the engine reads.
 */

const DAY = 24 * 60 * 60 * 1000

/** Fields that replace a record's defaults, or add to them. */
interface Fields {
	[field: string]: Field
}

type Field = string | number | boolean | Field[] | Fields

/** A day before now, or after it, as the apps write a time. */
function days(count: number): string {
	return new Date(Date.now() + count * DAY).toISOString()
}

/** Forty hex digits, as a torrent's id. */
function hash(number: number): string {
	return number.toString(16).padStart(40, '0')
}

const quality = { quality: { id: 3, name: 'WEBDL-1080p', source: 'web', resolution: 1080 } }

const mediaInfo = { videoCodec: 'h264', resolution: '1920x1080', audioLanguages: 'eng' }

const PACK = 'Saltmarsh.S02.1080p.WEB'

const downloads = {
	/** Under way, at 42%. */
	running: { hash: hash(0xa1), name: 'The.Long.Tide.2024.1080p.WEB' },
	/** Under way, and holds three episodes. */
	pack: { hash: hash(0xa2), name: PACK },
	/** Finished, and its import is blocked. */
	blocked: { hash: hash(0xa3), name: 'Night.Ferry.2023.1080p.WEB' },
	/** Failed in the client. */
	broken: { hash: hash(0xa4), name: 'Harbour.Lights.S01E03.1080p.WEB' },
}

function torrent({ hash: id, name }: { hash: string; name: string }, more: Fields) {
	return {
		hash: id,
		name,
		state: 'downloading',
		progress: 0.42,
		size: 4_000_000_000,
		downloaded: 1_680_000_000,
		dlspeed: 12_500_000,
		eta: 186,
		num_seeds: 14,
		num_leechs: 3,
		save_path: '/downloads',
		added_on: Math.floor(Date.now() / 1000) - 600,
		...more,
	}
}

function queued(id: number, download: { hash: string; name: string }, more: Fields) {
	return {
		id,
		title: download.name,
		downloadId: download.hash.toUpperCase(),
		status: 'downloading',
		trackedDownloadStatus: 'ok',
		trackedDownloadState: 'downloading',
		statusMessages: [],
		protocol: 'torrent',
		downloadClient: 'qbittorrent',
		size: 4_000_000_000,
		sizeleft: 2_320_000_000,
		added: days(-1),
		...more,
	}
}

function movie(id: number, title: string, more: Fields = {}) {
	return {
		id,
		title,
		year: 2024,
		status: 'released',
		monitored: true,
		hasFile: false,
		movieFileId: 0,
		isAvailable: true,
		minimumAvailability: 'released',
		inCinemas: days(-200),
		digitalRelease: days(-100),
		tmdbId: 9_400_000 + id,
		qualityProfileId: 1,
		path: `/movies/${title}`,
		added: days(-90),
		lastSearchTime: days(-1),
		...more,
	}
}

function movieFile(id: number, movieId: number) {
	return {
		id,
		movieId,
		path: `/movies/${movieId}.mkv`,
		size: 6_200_000_000,
		quality,
		mediaInfo,
		dateAdded: days(-80),
	}
}

/** What the mock Radarr holds. */
export function radarr(): Fields {
	return {
		version: '5.26.2.10099',
		movies: [
			movie(1, 'Quiet Orchard', { hasFile: true, movieFileId: 501, year: 2021 }),
			movie(2, 'The Long Tide'),
			movie(3, 'Night Ferry', { year: 2023 }),
			movie(4, 'Copper Sky', { year: 2022 }),
			movie(5, 'Winter Signal', {
				status: 'announced',
				isAvailable: false,
				inCinemas: days(60),
				digitalRelease: days(120),
				year: 2027,
			}),
			movie(6, 'Paper Lanterns', { monitored: false, year: 2019 }),
		],
		movieFiles: [movieFile(501, 1)],
		queue: [
			queued(1, downloads.running, { movieId: 2 }),
			queued(2, downloads.blocked, {
				movieId: 3,
				status: 'completed',
				trackedDownloadStatus: 'warning',
				trackedDownloadState: 'importBlocked',
				sizeleft: 0,
				statusMessages: [
					{
						title: downloads.blocked.name,
						messages: ['No files found are eligible for import in /downloads'],
					},
				],
			}),
		],
		qualityProfiles: [{ id: 1, name: 'Example Profile' }],
	}
}

function series(id: number, title: string, more: Fields = {}) {
	return {
		id,
		title,
		status: 'continuing',
		monitored: true,
		runtime: 45,
		seasons: [{ seasonNumber: 1, monitored: true }],
		tvdbId: 910_000 + id,
		seriesType: 'standard',
		qualityProfileId: 1,
		path: `/tv/${title}`,
		added: days(-300),
		...more,
	}
}

interface EpisodeOf {
	seriesId: number
	season: number
	number: number
	/** Days from now it airs, before it when negative. */
	airs: number
	file?: boolean
}

function episode({ seriesId, season, number, airs, file = false }: EpisodeOf) {
	const id = seriesId * 1000 + season * 100 + number

	return {
		id,
		seriesId,
		seasonNumber: season,
		episodeNumber: number,
		title: `Chapter ${number}`,
		airDateUtc: days(airs),
		monitored: true,
		hasFile: file,
		episodeFileId: file ? id : 0,
		tvdbId: 8_100_000 + id,
		lastSearchTime: days(-1),
	}
}

interface RunOf {
	seriesId: number
	season: number
	/** Days from now the first one airs. */
	from: number
	count: number
	has: number
}

/** `count` episodes of a season, a week apart, the first `has` of them with a file. */
function run({ seriesId, season, from, count, has }: RunOf) {
	return Array.from({ length: count }, (_, index) =>
		episode({
			seriesId,
			season,
			number: index + 1,
			airs: from + index * 7,
			file: index < has,
		}),
	)
}

/** What the mock Sonarr holds. */
export function sonarr(): Fields {
	const episodes = [
		// A whole first season, and a second of which a pack brings three episodes
		...run({ seriesId: 1, season: 1, from: -400, count: 8, has: 8 }),
		...run({ seriesId: 1, season: 2, from: -30, count: 6, has: 2 }),
		// The third episode's download failed, the fourth is missing
		...run({ seriesId: 2, season: 1, from: -60, count: 4, has: 2 }),
		// Everything that aired is here
		...run({ seriesId: 3, season: 1, from: -90, count: 5, has: 5 }),
		...run({ seriesId: 4, season: 1, from: -200, count: 3, has: 1 }),
	]

	return {
		version: '4.0.15.2941',
		series: [
			series(1, 'Saltmarsh', {
				seasons: [
					{ seasonNumber: 1, monitored: true },
					{ seasonNumber: 2, monitored: true },
				],
			}),
			series(2, 'Harbour Lights'),
			series(3, 'Glass Mountain', { status: 'ended', ended: true }),
			series(4, 'Little Comet', { seriesType: 'anime' }),
		],
		episodes,
		episodeFiles: episodes.flatMap((one) =>
			one.hasFile
				? [
						{
							id: one.episodeFileId,
							seriesId: one.seriesId,
							seasonNumber: one.seasonNumber,
							path: `/tv/${one.id}.mkv`,
							size: 1_450_000_000,
							quality,
							mediaInfo,
							dateAdded: days(-20),
						},
					]
				: [],
		),
		queue: [
			...[1203, 1204, 1205].map((episodeId, index) =>
				queued(10 + index, downloads.pack, { seriesId: 1, episodeId, seasonNumber: 2 }),
			),
			queued(20, downloads.broken, {
				seriesId: 2,
				episodeId: 2103,
				seasonNumber: 1,
				status: 'failed',
				trackedDownloadStatus: 'error',
				trackedDownloadState: 'failedPending',
				errorMessage: 'The download is missing files',
			}),
		],
		qualityProfiles: [{ id: 1, name: 'Example Profile' }],
	}
}

/** What the mock qBittorrent holds. */
export function qbittorrent(): Fields {
	return {
		version: 'v5.2.4',
		webapi_version: '2.15.1',
		torrents: [
			torrent(downloads.running, {}),
			torrent(downloads.pack, { progress: 0.75, dlspeed: 3_000_000, eta: 900 }),
			torrent(downloads.blocked, { state: 'stalledUP', progress: 1, dlspeed: 0 }),
			torrent(downloads.broken, { state: 'missingFiles', progress: 0.1, dlspeed: 0 }),
		],
		connection_status: 'connected',
	}
}
