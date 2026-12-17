import type { MovieRow, SeasonCell, SeriesProgress } from '@octarr/core/api/healer-library'
import type { RequestTimeline } from '@octarr/core/api/healer-outcomes'

import { type Label, spoken } from './healer'
import { ending, requestStage } from './outcomes'

/** An episode as every app writes it: `S02E06`. */
export function episodeCode(season: number, episode: number): string {
	return `S${`${season}`.padStart(2, '0')}E${`${episode}`.padStart(2, '0')}`
}

/**
 * How a show stands now. What is missing comes before how far a request once got: a show that
 * was complete last month and lacks last night's episode is not "in the library".
 */
export function showStatus(progress: SeriesProgress): Label {
	if (progress.latestMissing) {
		return { label: 'Latest episode missing', variant: 'destructive' }
	}

	if (progress.absent > 0) {
		return { label: 'Missing episodes', variant: 'warning' }
	}

	if (progress.aired === 0) {
		return progress.airing === 'upcoming' || progress.nextAirAt !== null
			? { label: 'Upcoming', variant: 'info' }
			: { label: 'Nothing aired yet', variant: 'neutral' }
	}

	if (progress.airing === 'continuing' || progress.nextAirAt !== null) {
		return { label: 'Ongoing', variant: 'info' }
	}

	if (progress.airing === 'ended') {
		return { label: 'Complete', variant: 'success' }
	}

	return { label: 'Up to date', variant: 'success' }
}

/** How much of what aired has a file, and the latest episode when that is the one missing. */
export function coverage(progress: SeriesProgress): string {
	if (progress.aired === 0) {
		return progress.nextAirAt === null ? 'No air date yet' : 'Waiting for the premiere'
	}

	const count = `${progress.aired - progress.absent} of ${progress.aired} aired episodes`

	if (progress.latestMissing && progress.latestSeason !== null && progress.latestEpisode !== null) {
		return `${count} · ${episodeCode(progress.latestSeason, progress.latestEpisode)} missing`
	}

	return count
}

/** Whether a show lacks something that aired. */
export function showIncomplete(progress: SeriesProgress, seasons: readonly SeasonCell[]): boolean {
	return progress.absent > 0 || seasons.some((cell) => cell.number > 0 && cell.present < cell.aired)
}

/** How a season of the library grid reads. */
export function seasonStatus(cell: SeasonCell): Label {
	const absent = Math.max(cell.aired - cell.present, 0)

	if (absent > 0 && !cell.monitored) {
		return { label: 'Not monitored', variant: 'neutral' }
	}

	if (absent > 0) {
		return { label: `${absent} missing`, variant: 'destructive' }
	}

	if (cell.aired === 0) {
		return { label: cell.episodes === 0 ? 'No episodes' : 'Upcoming', variant: 'info' }
	}

	if (cell.aired < cell.episodes) {
		return { label: 'Up to date', variant: 'info' }
	}

	return { label: 'Complete', variant: 'success' }
}

/** Where an item is on its way to something playable, as a person would say it. */
const states = new Map<string, string>([
	['not_due', 'Not released yet'],
	['wanted', 'Waiting for a search'],
	['no_release', 'No release found'],
	['rejected_by_profile', 'No release fits the quality profile'],
	['grabbed', 'Sent to the download client'],
	['no_metadata', 'Download is starting'],
	['downloading', 'Downloading'],
	['stalled', 'Download stalled'],
	['downloaded', 'Downloaded, waiting for import'],
	['import_blocked', 'Import blocked'],
	['imported', 'Imported, not on the media server yet'],
	['visible', 'Ready to watch'],
	['complete', 'Ready to watch'],
	['unmonitored', 'Not monitored'],
])

/** An item's state; one the apps do not monitor has none. */
export function itemState(state: string | null): string {
	return state === null ? 'Not monitored' : (states.get(state) ?? spoken(state))
}

/** The badge an item's state gets. */
export function itemStateLabel(item: {
	state: string | null
	hasFile: boolean
	overdue: boolean
}): Label {
	if (item.hasFile && !item.overdue) {
		return { label: itemState(item.state ?? 'visible'), variant: 'success' }
	}

	if (item.state === 'not_due' || item.state === null || item.state === 'unmonitored') {
		return { label: itemState(item.state), variant: 'neutral' }
	}

	return { label: itemState(item.state), variant: item.overdue ? 'destructive' : 'info' }
}

/** How a movie stands: whether it can be watched, and if not, what it waits for. */
export function movieStatus(movie: MovieRow): Label {
	if (movie.hasFile) {
		return movie.overdue
			? { label: 'Has a file, needs a check', variant: 'warning' }
			: { label: 'Ready to watch', variant: 'success' }
	}

	if (!movie.monitored) {
		return { label: 'Not monitored', variant: 'neutral' }
	}

	if (movie.state === 'not_due') {
		return { label: 'Not released yet', variant: 'info' }
	}

	if (movie.missing || movie.overdue) {
		return { label: 'Missing', variant: 'destructive' }
	}

	return { label: itemState(movie.state), variant: 'info' }
}

/** What a movie waits for, when its status alone does not say. */
export function movieNote(movie: MovieRow): string | null {
	if (movie.hasFile && !movie.overdue) {
		return null
	}

	if (movie.hasFile) {
		return 'A check of the file or its subtitles failed.'
	}

	if (!movie.monitored || movie.state === null || movie.state === 'not_due') {
		return null
	}

	return movie.overdue ? `${itemState(movie.state)}, longer than expected` : itemState(movie.state)
}

/** The page of a show, or of one season of it. */
export function showHref(app: string, series: number, season?: number): string {
	const query = new URLSearchParams({ app, series: `${series}` })

	if (season !== undefined) {
		query.set('season', `${season}`)
	}

	return `/healer/explain?${query}`
}

/** The page of a movie. */
export function movieHref(app: string, movie: number): string {
	return `/healer/explain?${new URLSearchParams({ app, movie: `${movie}` })}`
}

/** What each thing the healer noticed about a request means, and what to do about it. */
const findings = new Map<string, string>([
	[
		'shown_pending',
		'Seerr still shows this request as on its way. It catches up at its next availability sync.',
	],
	[
		'shown_available',
		'Seerr shows this as available, but the media server lacks some of the files.',
	],
	[
		'not_created',
		'The request was approved, but Sonarr or Radarr has no entry for it. Check the connection from Seerr to that app.',
	],
	['not_monitored', 'Monitoring is off for it in Sonarr or Radarr, so nothing will download.'],
])

/** A finding about a request, in words. */
export function requestFinding(name: string): string {
	return findings.get(name) ?? spoken(name)
}

/**
 * How a request stands now. A show's missing episodes come first: a request can have reached the
 * library and still lack what aired since.
 */
export function requestStatus(request: RequestTimeline): Label {
	if (request.ending !== null) {
		return ending(request.ending)
	}

	if (request.progress !== null && request.stage !== null) {
		return showStatus(request.progress)
	}

	if (request.stage === null) {
		return { label: 'Not started', variant: 'neutral' }
	}

	if (request.stage === 'in_library' || request.stage === 'complete') {
		return { label: 'Ready to watch', variant: 'success' }
	}

	return requestStage(request.stage)
}

/** The page of what a request asked for, once it is matched to a library entry. */
export function requestHref(request: RequestTimeline): string | null {
	if (request.app === null || request.mediaId === null) {
		return null
	}

	return request.mediaType === 'movie'
		? movieHref(request.app, request.mediaId)
		: showHref(request.app, request.mediaId)
}

/** What a request's row says under its status. */
export function requestNote(request: RequestTimeline): string {
	if (request.ending !== null) {
		return request.ending === 'declined'
			? 'It was declined in Seerr.'
			: 'It failed in Seerr. Open the request there to see why.'
	}

	if (request.progress !== null && request.stage !== null) {
		return coverage(request.progress)
	}

	return request.nextStep
}
