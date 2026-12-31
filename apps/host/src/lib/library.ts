import type {
	ContentDownload,
	ContentFilter,
	ContentKind,
	ContentStatus,
	ContentStatusCount,
	ContentTab,
	ContentTitle,
} from '@octarr/core/api/healer-content'
import type { ContentItem, ContentSeason } from '@octarr/core/api/healer-content-detail'
import type { StatusGlyph, StatusTone } from '@octarr/ui/status-icon'

import { reasonOf, type TitleReason } from './reason'

/**
 * Each status's sign and its word, in the order the page offers them. "Issues" is no status of its
 * own: it stands for whatever needs a look.
 */
export const STATUSES: Record<
	ContentFilter,
	{ label: string; glyph: StatusGlyph; tone: StatusTone }
> = {
	issues: { label: 'Has issues', glyph: 'alert', tone: 'destructive' },
	available: { label: 'Available', glyph: 'check', tone: 'success' },
	partial: { label: 'Partly available', glyph: 'half', tone: 'warning' },
	downloading: { label: 'Downloading', glyph: 'arrow', tone: 'accent' },
	queued: { label: 'Queued', glyph: 'clock', tone: 'neutral' },
	importing: { label: 'Importing', glyph: 'folder', tone: 'accent' },
	stalled: { label: 'Stalled', glyph: 'pause', tone: 'destructive' },
	import_blocked: { label: 'Import blocked', glyph: 'blocked', tone: 'destructive' },
	failed: { label: 'Download failed', glyph: 'cross', tone: 'destructive' },
	missing: { label: 'Missing', glyph: 'gap', tone: 'warning' },
	upcoming: { label: 'Upcoming', glyph: 'calendar', tone: 'info' },
	unmonitored: { label: 'Not monitored', glyph: 'hidden', tone: 'neutral' },
}

export const TABS: Record<ContentTab, string> = {
	movies: 'Movies',
	shows: 'TV shows',
	anime: 'Anime',
}

/** The tab a title is under, as the engine sorts them. */
export function tabOf(title: Pick<ContentTitle, 'kind' | 'anime'>): ContentTab {
	if (title.kind === 'movie') {
		return 'movies'
	}

	return title.anime ? 'anime' : 'shows'
}

/** The names the library's query takes, and nothing else, so a link carries only what was asked. */
const QUERY_KEYS = ['tab', 'status', 'q', 'page'] as const

/** How many titles a page holds: whole rows at every width of the grid. */
export const PER_PAGE = 48

/** `text` as a filter, or `null` when it names none. */
export function filterOf(text: string | null): ContentFilter | null {
	return text !== null && isFilter(text) ? text : null
}

function isFilter(text: string): text is ContentFilter {
	return Object.hasOwn(STATUSES, text)
}

/** The library's query, out of a page's address. */
export function libraryQuery(url: URL): URLSearchParams {
	const query = new URLSearchParams()

	for (const key of QUERY_KEYS) {
		const value = url.searchParams.get(key)?.trim() ?? ''

		if (value !== '') {
			query.set(key, value.slice(0, 200))
		}
	}

	return query
}

/** Home with `query`, changed. A change to what is listed starts from its first page. */
export function libraryHref(
	query: URLSearchParams,
	changes: Partial<Record<(typeof QUERY_KEYS)[number], string | null>> = {},
): string {
	const next = new URLSearchParams(query)

	if (!Object.hasOwn(changes, 'page')) {
		next.delete('page')
	}

	for (const [key, value] of Object.entries(changes)) {
		if (value === null || value === '') {
			next.delete(key)
		} else {
			next.set(key, value)
		}
	}

	const search = next.toString()

	return search === '' ? '/' : `/?${search}`
}

/** The page of one title, narrowed to the episodes in one status when `status` says so. */
export function titleHref(
	title: { app: string; kind: ContentKind; id: number },
	status: ContentFilter | null = null,
): string {
	const path = `/library/${encodeURIComponent(title.app)}/${title.kind}/${title.id}`

	return status === null ? path : `${path}?${new URLSearchParams({ status })}`
}

/** The engine passes the poster on from the app, whose key the browser never holds. */
export function posterSrc(title: { app: string; kind: ContentKind; id: number }): string {
	return `/api/v1/healer/poster/${encodeURIComponent(title.app)}/${title.kind}/${title.id}`
}

/** Why an item is where it is, in full. */
export function explainHref(title: ContentTitle, item: ContentItem): string {
	const query = new URLSearchParams({ app: title.app })

	if (title.kind === 'movie') {
		query.set('movie', `${title.id}`)
	} else {
		query.set('series', `${title.id}`)
		query.set('season', `${item.season ?? 0}`)
		query.set('episode', `${item.number ?? 0}`)
	}

	return `/healer/explain?${query}`
}

/** An episode as every app writes it: `S02E06`. */
export function episodeCode(season: number | null, episode: number | null): string {
	return `S${`${season ?? 0}`.padStart(2, '0')}E${`${episode ?? 0}`.padStart(2, '0')}`
}

export function seasonName(number: number): string {
	return number === 0 ? 'Specials' : `Season ${number}`
}

/** Whether a status is of something on its way, whether or not it moves. */
export function underWay(status: ContentStatus): boolean {
	return ['downloading', 'queued', 'importing', 'stalled', 'import_blocked', 'failed'].includes(
		status,
	)
}

/** A title in a line: what it is doing, then its year or how much of it is here. */
export function titleLine(title: ContentTitle): string {
	const { label } = STATUSES[title.status]

	if (title.kind === 'movie') {
		return title.year === null ? label : `${label}, ${title.year}`
	}

	return title.aired === 0
		? `${label}, nothing aired yet`
		: `${label}, ${title.present} of ${title.aired} episodes`
}

/** Why an item without a file and without a download is still missing, by how far octarr got. */
const WAITS = new Map([
	['wanted', 'No search has run yet.'],
	['searching', 'The indexers are being searched.'],
	['no_release', 'The last search found no release.'],
	['rejected_by_profile', 'The quality profile turned down every release found.'],
])

/** What went wrong with an item: the cause, then what the app itself said. */
export function problems(item: ContentItem): string[] {
	const known = item.causeTitle ?? WAITS.get(item.state ?? '')

	// The healer's own account names its rules and clocks. It is the last resort, for an issue that
	// nothing else puts in words
	const fallback = item.issue ? item.note : null

	return [...new Set([known ?? fallback, ...said(item.downloads)].filter((line) => line !== null))]
}

/** What the apps said about some downloads, each thing once. */
function said(downloads: readonly ContentDownload[]): string[] {
	const lines = downloads.flatMap(({ problem, messages }) => [problem, ...messages])

	return [...new Set(lines.filter((line) => line !== null))]
}

/** How many downloads a title tells of before it sends the reader to its page. */
const DOWNLOADS_SHOWN = 3

/** What a title tells when it is lifted off the grid: its page tells the rest. */
export interface TitleSummary {
	/** The downloads with a problem before the others. */
	downloads: ContentDownload[]
	/** How many more there are. */
	more: number
	reason: TitleReason | null
}

function isTroubled(download: ContentDownload): boolean {
	return said([download]).length > 0
}

export function titleSummary(title: ContentTitle): TitleSummary {
	const downloads = [
		...title.downloads.filter((download) => isTroubled(download)),
		...title.downloads.filter((download) => !isTroubled(download)),
	].slice(0, DOWNLOADS_SHOWN)

	return {
		downloads,
		more: title.downloads.length - downloads.length,
		reason: reasonOf(title),
	}
}

/**
 * Whether something is wrong that a status does not show, such as a blocked upgrade of a movie
 * that is there: an issue gets a sign of its own then.
 */
export function unsaid({ status, issue }: Pick<ContentItem, 'status' | 'issue'>): boolean {
	return issue && STATUSES[status].tone !== 'destructive'
}

/** Whether an item is one `filter` asks for; every item is when there is none. */
export function matches(item: ContentItem, filter: ContentFilter | null): boolean {
	if (filter === null) {
		return true
	}

	return filter === 'issues' ? item.issue : item.status === filter
}

/** A season as the title's page lists it. */
export interface SeasonView {
	season: ContentSeason
	/** The episodes the filter asks for. */
	episodes: ContentItem[]
	/** Whether it starts open. */
	open: boolean
}

/** Whether something happens in a season: an issue, or a download on its way. */
function isBusy(season: ContentSeason): boolean {
	return season.issues > 0 || underWay(season.status)
}

/**
 * The seasons with the episodes `filter` asks for, those left with none dropped. The ones where
 * something happens start open; in a show where nothing does, the newest one.
 */
export function seasonViews(
	seasons: readonly ContentSeason[],
	filter: ContentFilter | null,
): SeasonView[] {
	const quiet = !seasons.some((season) => isBusy(season))

	// A season nothing is known of yet is not listed, so it is not the one to open
	const newest = seasons.find(({ episodes }) => episodes.length > 0)

	return seasons.flatMap((season) => {
		const episodes = season.episodes.filter((episode) => matches(episode, filter))

		const open = filter !== null || isBusy(season) || (quiet && season === newest)

		return episodes.length === 0 ? [] : [{ season, episodes, open }]
	})
}

/**
 * The filters a show's own episodes can be narrowed by, each with how many it would list. The
 * current one stays when nothing has it any more, so it can be let go.
 */
export function episodeFilters(
	seasons: readonly ContentSeason[],
	current: ContentFilter | null = null,
): ContentStatusCount[] {
	const episodes = seasons.flatMap((season) => season.episodes)

	return Object.keys(STATUSES)
		.filter((filter) => isFilter(filter))
		.map((status) => ({
			status,
			count: episodes.filter((episode) => matches(episode, status)).length,
		}))
		.filter(({ status, count }) => count > 0 || status === current)
}
