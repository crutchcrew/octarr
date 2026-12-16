/**
 * The invented library of the healer outcomes spec, as its Sonarr lists it: a series, an older
 * entry of it removed upstream that holds its missing episodes, and a second series a season
 * pack filled.
 */
/** What the outcomes spec looks for. Every name and number is made up. */
export const OUTCOMES_FIXTURE = {
	survivor: 'Lantern Bay',
	source: 'Lantern Bay Archive',
	filled: 'Harbor Lights',
	pack: 'Harbor.Lights.S01.1080p.WEB',
	single: 'Harbor.Lights.S01E02.720p.WEB',
	packHash: hash(0xa1),
	singleHash: hash(0xb2),
	request: 7,
	/** The bytes of each file of the pack; the single episode holds twice as many. */
	size: 4096,
}

/** Forty hex digits, as a torrent's id. */
function hash(number: number): string {
	return number.toString(16).padStart(40, '0')
}

/** A series as Sonarr lists it, with the fields the healer reads. */
function series(id: number, title: string) {
	return {
		id,
		title,
		alternateTitles: [],
		sortTitle: title.toLowerCase(),
		status: 'continuing',
		ended: false,
		overview: 'An invented series for tests.',
		network: 'Example Network',
		images: [],
		seasons: [
			{ seasonNumber: 0, monitored: false },
			{ seasonNumber: 1, monitored: true },
		],
		year: 2020,
		path: `/tv/${title}`,
		qualityProfileId: 1,
		seasonFolder: true,
		monitored: true,
		monitorNewItems: 'all',
		useSceneNumbering: false,
		runtime: 45,
		tvdbId: 900_000 + id,
		tvRageId: 0,
		tvMazeId: 0,
		tmdbId: 0,
		firstAired: '2020-01-05T00:00:00Z',
		seriesType: 'standard',
		cleanTitle: title.toLowerCase().replaceAll(' ', ''),
		imdbId: `tt${9_000_000 + id}`,
		titleSlug: title.toLowerCase().replaceAll(' ', '-'),
		rootFolderPath: '/tv/',
		genres: ['Drama'],
		tags: [],
		added: '2021-03-04T05:06:07Z',
		ratings: { votes: 0, value: 0 },
		languageProfileId: 1,
		airTime: '21:00',
		originalLanguage: { id: 1, name: 'English' },
		lastAired: '2020-01-26T00:00:00Z',
		statistics: {
			seasonCount: 1,
			episodeFileCount: 2,
			episodeCount: 4,
			totalEpisodeCount: 4,
			sizeOnDisk: 3_000_000_000,
			releaseGroups: [],
			percentOfEpisodes: 50,
		},
	}
}

/** An episode as Sonarr lists it. */
interface EpisodeOf {
	id: number
	seriesId: number
	number: number
	/** Its file's id; without one it is missing. */
	file: number | null
	/** The episode of the survivor whose title and air date it has: its own number otherwise. */
	aired?: number
}

/** An aired, monitored episode; with a file id it has its file. */
function episode({ id, seriesId, number, file, aired = number }: EpisodeOf) {
	return {
		id,
		seriesId,
		tvdbId: 8_000_000 + id,
		episodeFileId: file ?? 0,
		seasonNumber: 1,
		episodeNumber: number,
		title: `Example Episode ${aired}`,
		airDate: `2020-01-${`${5 + (aired - 1) * 7}`.padStart(2, '0')}`,
		airDateUtc: `2020-01-${`${6 + (aired - 1) * 7}`.padStart(2, '0')}T02:00:00Z`,
		lastSearchTime: '2024-05-06T07:08:09Z',
		runtime: 45,
		overview: 'An invented episode for tests.',
		hasFile: file !== null,
		monitored: true,
		absoluteEpisodeNumber: number,
		unverifiedSceneNumbering: false,
		images: [],
	}
}

/** An episode file at `path`, as Sonarr lists it. */
function episodeFile({
	id,
	seriesId,
	path,
	size,
}: {
	id: number
	seriesId: number
	path: string
	size: number
}) {
	return {
		id,
		seriesId,
		seasonNumber: 1,
		relativePath: path.split('/').slice(-2).join('/'),
		path,
		size,
		dateAdded: '2021-03-05T06:07:08Z',
		sceneName: 'Example.Episode',
		releaseGroup: 'EXAMPLE',
		languages: [{ id: 1, name: 'English' }],
		quality: {
			quality: { id: 3, name: 'WEBDL-1080p', source: 'web', resolution: 1080 },
			revision: { version: 1, real: 0, isRepack: false },
		},
		customFormats: [],
		customFormatScore: 0,
		indexerFlags: 0,
		releaseType: 'singleEpisode',
		mediaInfo: {
			id: 0,
			audioBitrate: 640_000,
			audioChannels: 5.1,
			audioCodec: 'EAC3',
			audioLanguages: 'eng',
			audioStreamCount: 1,
			videoBitDepth: 8,
			videoBitrate: 8_000_000,
			videoCodec: 'h264',
			videoFps: 23.976,
			videoDynamicRange: '',
			videoDynamicRangeType: '',
			resolution: '1920x1080',
			runTime: '45:00',
			scanType: 'Progressive',
			subtitles: 'eng',
		},
		qualityCutoffNotMet: false,
	}
}

/** Where Sonarr keeps episode `number` of `title`'s first season. */
export function libraryPath(title: string, number: number): string {
	return `/tv/${title}/Season 01/${title} - S01E${`${number}`.padStart(2, '0')}.mkv`
}

/** What the mock Sonarr serves, in the shape of its state. */
export interface SonarrMock {
	version: string
	series: object[]
	episodes: object[]
	episodeFiles: object[]
}

/** The mock Sonarr's state: every series, episode and file of the invented library. */
export function sonarr(): SonarrMock {
	const { survivor, source, filled, size } = OUTCOMES_FIXTURE

	// The survivor has its first two episodes; the old entry, removed upstream, holds the
	// other two under its own numbering, with the same titles and air dates
	const old = { ...series(2, source), status: 'deleted', imdbId: series(1, survivor).imdbId }

	const survivorEpisodes = [1, 2, 3, 4].map((number) =>
		episode({ id: 100 + number, seriesId: 1, number, file: number <= 2 ? 500 + number : null }),
	)

	const sourceEpisodes = [3, 4].map((aired) =>
		episode({ id: 200 + aired, seriesId: 2, number: aired - 2, file: 600 + aired, aired }),
	)

	// Every episode of the second series is in the library, imported from the pack
	const filledEpisodes = [1, 2, 3].map((number) =>
		episode({ id: 300 + number, seriesId: 3, number, file: 700 + number }),
	)

	return {
		version: '4.0.15.2941',
		series: [series(1, survivor), old, series(3, filled)],
		episodes: [...survivorEpisodes, ...sourceEpisodes, ...filledEpisodes],
		episodeFiles: [
			...[1, 2].map((number) =>
				episodeFile({
					id: 500 + number,
					seriesId: 1,
					path: libraryPath(survivor, number),
					size: 1_500_000_000,
				}),
			),
			...[3, 4].map((number) =>
				episodeFile({
					id: 600 + number,
					seriesId: 2,
					path: libraryPath(source, number - 2),
					size: 1_500_000_000,
				}),
			),
			...[1, 2, 3].map((number) =>
				episodeFile({ id: 700 + number, seriesId: 3, path: libraryPath(filled, number), size }),
			),
		],
	}
}
