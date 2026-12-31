import { describe, expect, it } from 'bun:test'

import type { ContentDownload, ContentStatus, ContentTitle } from '@octarr/core/api/healer-content'
import type { ContentItem, ContentSeason } from '@octarr/core/api/healer-content-detail'

import {
	episodeFilters,
	filterOf,
	libraryHref,
	libraryQuery,
	problems,
	seasonViews,
	titleHref,
	titleLine,
	titleSummary,
	unsaid,
} from './library'

function download(more: Partial<ContentDownload> = {}): ContentDownload {
	return {
		reference: 't1',
		client: 'torrents',
		release: 'A.Release',
		state: 'downloading',
		progress: 250,
		size: 1000,
		sizeLeft: 750,
		seeds: 4,
		cause: null,
		problem: null,
		messages: [],
		...more,
	}
}

function title(more: Partial<ContentTitle> = {}): ContentTitle {
	return {
		app: 'films',
		id: 1,
		kind: 'movie',
		title: 'Quiet Orchard',
		year: 2001,
		anime: false,
		monitored: true,
		status: 'available',
		statuses: [],
		issues: 0,
		aired: 1,
		present: 1,
		nextAirAt: null,
		note: null,
		cause: null,
		downloads: [],
		...more,
	}
}

function episode(status: ContentStatus, more: Partial<ContentItem> = {}): ContentItem {
	return {
		id: 1,
		key: null,
		season: 1,
		number: 1,
		title: 'Pilot',
		airDate: null,
		monitored: true,
		status,
		state: null,
		issue: false,
		overdue: false,
		note: null,
		cause: null,
		causeTitle: null,
		incidentId: null,
		since: null,
		file: null,
		downloads: [],
		...more,
	}
}

function season(number: number, status: ContentStatus, episodes: ContentItem[]): ContentSeason {
	return {
		number,
		monitored: true,
		status,
		statuses: [],
		issues: episodes.filter((one) => one.issue).length,
		aired: episodes.length,
		present: 0,
		episodes,
	}
}

describe('library', () => {
	it('keeps only its own query, and starts a changed list from its first page', () => {
		const query = libraryQuery(new URL('http://x/?tab=movies&q=%20sea%20&page=3&other=1&status='))

		const paged = libraryHref(query, { page: '4' })

		expect(query.toString()).toBe('tab=movies&q=sea&page=3')
		expect(paged).toBe('/?tab=movies&q=sea&page=4')
		expect(libraryHref(query, { status: 'issues' })).toBe('/?tab=movies&q=sea&status=issues')
		expect(libraryHref(new URLSearchParams())).toBe('/')
	})

	it('takes a filter it knows and no other word', () => {
		const filters = ['issues', 'import_blocked', 'toString', '', null].map((text) => filterOf(text))

		expect(filters).toEqual(['issues', 'import_blocked', null, null, null])
	})

	it('names a title by its app, whatever the app is called', () => {
		const href = titleHref({ app: 'tv/4k', kind: 'series', id: 7 }, 'missing')

		expect(href).toBe('/library/tv%2F4k/series/7?status=missing')
	})

	it('says each problem of an item once', () => {
		const item = episode('import_blocked', {
			issue: true,
			causeTitle: 'The import is blocked',
			note: 'Missing: the import is blocked (F-I1).',
			downloads: [download({ problem: 'Not an upgrade', messages: ['No files', 'No files'] })],
		})

		const lines = problems(item)

		expect(lines).toEqual(['The import is blocked', 'Not an upgrade', 'No files'])
	})

	it('says in words how far a missing item got, and quotes the healer only for an issue', () => {
		const note = 'On its way: no_release, within its backlog_search budget.'

		const waiting = problems(episode('missing', { state: 'no_release', note }))
		const quiet = problems(episode('downloading', { state: 'downloading', note }))
		const unexplained = problems(episode('stalled', { state: 'stalled', issue: true, note }))

		expect(waiting).toEqual(['The last search found no release.'])
		expect(quiet).toEqual([])
		expect(unexplained).toEqual([note])
	})

	it('opens the seasons where something happens, or else the newest', () => {
		const calm = [
			season(2, 'available', [episode('available')]),
			season(1, 'missing', [episode('missing')]),
		]

		const busy = [...calm, season(0, 'failed', [episode('failed', { issue: true })])]

		expect(seasonViews(calm, null).map((view) => view.open)).toEqual([true, false])
		expect(seasonViews(busy, null).map((view) => view.open)).toEqual([false, false, true])
		// A season without an episode is not listed, and the next one opens in its place
		expect(
			seasonViews([season(9, 'upcoming', []), ...calm], null).map((view) => view.open),
		).toEqual([true, false])
	})

	it('narrows a show to the episodes in one status', () => {
		const seasons = [
			season(2, 'available', [episode('available')]),
			season(1, 'partial', [
				episode('available'),
				episode('missing', { id: 2 }),
				episode('stalled', { id: 3, issue: true }),
			]),
		]

		const missing = seasonViews(seasons, 'missing')

		expect(missing.map((view) => [view.season.number, view.episodes.map(({ id }) => id)])).toEqual([
			[1, [2]],
		])
		expect(episodeFilters(seasons)).toEqual([
			{ status: 'issues', count: 1 },
			{ status: 'available', count: 2 },
			{ status: 'stalled', count: 1 },
			{ status: 'missing', count: 1 },
		])
		expect(episodeFilters(seasons, 'failed')).toContainEqual({ status: 'failed', count: 0 })
	})

	it('tells of the downloads with a problem first, and of a few only', () => {
		const calm = [1, 2, 3].map((id) => download({ reference: `t${id}` }))

		const blocked = download({ reference: 't4', problem: 'Not an upgrade' })

		const summary = titleSummary(title({ issues: 1, downloads: [...calm, blocked] }))

		expect(summary.downloads.map(({ reference }) => reference)).toEqual(['t4', 't1', 't2'])
		expect(summary.more).toBe(1)
		expect(summary.reason).toEqual({ text: 'Not an upgrade', others: 0 })
	})

	it('names what is wrong with a title once, in a few words where it knows some', () => {
		const packed = download({ cause: 'F-I9', problem: 'The video is packed inside an archive' })

		const refused = download({ messages: ['Not an upgrade', 'Sample'] })

		const troubled = title({ issues: 1, downloads: [packed, packed, refused] })

		expect(titleSummary(troubled).reason).toEqual({ text: 'Needs unpacking', others: 1 })
	})

	it('quotes the healer on a title only for an issue nothing else puts in words', () => {
		const note = 'Overdue: no release was found.'

		expect(titleSummary(title({ note })).reason).toBeNull()
		expect(titleSummary(title({ note, issues: 1 })).reason).toEqual({ text: note, others: 0 })
		expect(titleSummary(title({ note, cause: 'F-S1', issues: 1 })).reason?.text).toBe(
			'Search is late',
		)
	})

	it('puts a title in a line', () => {
		const show = { kind: 'series', year: null, status: 'partial', present: 3, aired: 5 } as const

		expect(titleLine(title())).toBe('Available, 2001')
		expect(titleLine(title({ year: null }))).toBe('Available')
		expect(titleLine(title(show))).toBe('Partly available, 3 of 5 episodes')
		expect(titleLine(title({ ...show, aired: 0 }))).toBe('Partly available, nothing aired yet')
	})

	it('gives an issue a sign of its own where the status shows none', () => {
		expect(unsaid({ status: 'available', issue: true })).toBe(true)
		expect(unsaid({ status: 'failed', issue: true })).toBe(false)
		expect(unsaid({ status: 'available', issue: false })).toBe(false)
	})
})
