import { describe, expect, it } from 'bun:test'

import type { MovieRow, SeasonCell, SeriesProgress } from '@octarr/core/api/healer-library'
import type { RequestTimeline } from '@octarr/core/api/healer-outcomes'

import {
	coverage,
	episodeCode,
	itemState,
	itemStateLabel,
	movieHref,
	movieNote,
	movieStatus,
	requestFinding,
	requestHref,
	requestNote,
	requestStatus,
	seasonStatus,
	showHref,
	showIncomplete,
	showStatus,
} from './library'

/** A show that ended with every episode in place, with what a test says about it. */
function progress(over: Partial<SeriesProgress>): SeriesProgress {
	return {
		airing: 'ended',
		aired: 10,
		absent: 0,
		latestMissing: false,
		latestSeason: 1,
		latestEpisode: 10,
		nextAirAt: null,
		...over,
	}
}

/** A monitored season that aired in full and has every file, with what a test says about it. */
function cell(over: Partial<SeasonCell>): SeasonCell {
	return {
		number: 1,
		monitored: true,
		status: 'complete',
		episodes: 10,
		aired: 10,
		present: 10,
		missing: 0,
		queued: 0,
		notCovered: 0,
		notDue: 0,
		overdue: 0,
		...over,
	}
}

/** A monitored movie with its file, with what a test says about it. */
function movie(over: Partial<MovieRow>): MovieRow {
	return {
		app: 'radarr',
		id: 3,
		title: 'Dune',
		year: 2021,
		monitored: true,
		hasFile: true,
		state: 'visible',
		missing: false,
		overdue: false,
		cause: null,
		...over,
	}
}

/** A request for a show that reached the library, with what a test says about it. */
function request(over: Partial<RequestTimeline>): RequestTimeline {
	return {
		request: 9,
		title: 'Severance',
		mediaType: 'tv',
		app: 'sonarr',
		mediaId: 12,
		progress: null,
		stages: [],
		stage: 'in_library',
		ending: null,
		endingAt: null,
		nextStep: 'Nothing to do.',
		findings: [],
		held: false,
		updatedAt: 1000,
		...over,
	}
}

describe('healer library', () => {
	it('writes an episode as the apps do', () => {
		expect(episodeCode(2, 6)).toBe('S02E06')
		expect(episodeCode(12, 104)).toBe('S12E104')
	})

	it('says what a show lacks before how far it once got', () => {
		expect(showStatus(progress({ absent: 1, latestMissing: true })).label).toBe(
			'Latest episode missing',
		)
		expect(showStatus(progress({ absent: 3 })).label).toBe('Missing episodes')
		expect(showStatus(progress({ airing: 'continuing' })).label).toBe('Ongoing')
		expect(showStatus(progress({ airing: 'unknown', nextAirAt: 5000 })).label).toBe('Ongoing')
		expect(showStatus(progress({})).label).toBe('Complete')
		expect(showStatus(progress({ airing: 'unknown' })).label).toBe('Up to date')
	})

	it('tells a show that has not started from one with no date at all', () => {
		expect(showStatus(progress({ aired: 0, airing: 'upcoming' })).label).toBe('Upcoming')
		expect(showStatus(progress({ aired: 0, airing: 'unknown' })).label).toBe('Nothing aired yet')
		expect(coverage(progress({ aired: 0, nextAirAt: 5000 }))).toBe('Waiting for the premiere')
		expect(coverage(progress({ aired: 0 }))).toBe('No air date yet')
	})

	it('counts the aired episodes that have a file, and names the latest when it is the gap', () => {
		expect(coverage(progress({ absent: 2 }))).toBe('8 of 10 aired episodes')
		expect(
			coverage(progress({ absent: 1, latestMissing: true, latestSeason: 2, latestEpisode: 6 })),
		).toBe('9 of 10 aired episodes · S02E06 missing')
	})

	it('reads a season by what aired and lacks a file', () => {
		expect(seasonStatus(cell({})).label).toBe('Complete')
		expect(seasonStatus(cell({ present: 7 }))).toEqual({
			label: '3 missing',
			variant: 'destructive',
		})
		expect(seasonStatus(cell({ present: 7, monitored: false })).label).toBe('Not monitored')
		expect(seasonStatus(cell({ aired: 4, present: 4 })).label).toBe('Up to date')
		expect(seasonStatus(cell({ aired: 0, present: 0 })).label).toBe('Upcoming')
		expect(seasonStatus(cell({ episodes: 0, aired: 0, present: 0 })).label).toBe('No episodes')
	})

	it('leaves the specials out of whether a show is incomplete', () => {
		expect(showIncomplete(progress({}), [cell({ number: 0, present: 2 })])).toBe(false)
		expect(showIncomplete(progress({}), [cell({ present: 9 })])).toBe(true)
		expect(showIncomplete(progress({ absent: 1 }), [])).toBe(true)
	})

	it("says an item's state as a person would", () => {
		expect(itemState('visible')).toBe('Ready to watch')
		expect(itemState(null)).toBe('Not monitored')
		expect(itemState('brand_new')).toBe('Brand new')
		expect(itemStateLabel({ state: 'visible', hasFile: true, overdue: false }).variant).toBe(
			'success',
		)
		expect(itemStateLabel({ state: 'not_due', hasFile: false, overdue: false }).variant).toBe(
			'neutral',
		)
		expect(itemStateLabel({ state: 'wanted', hasFile: false, overdue: true })).toEqual({
			label: 'Waiting for a search',
			variant: 'destructive',
		})
		expect(itemStateLabel({ state: 'downloading', hasFile: false, overdue: false }).variant).toBe(
			'info',
		)
	})

	it('says whether a movie can be watched, and if not what it waits for', () => {
		expect(movieStatus(movie({})).label).toBe('Ready to watch')
		expect(movieNote(movie({}))).toBeNull()
		expect(movieStatus(movie({ overdue: true })).label).toBe('Has a file, needs a check')
		expect(movieNote(movie({ overdue: true }))).toBe('A check of the file or its subtitles failed.')
		expect(movieStatus(movie({ hasFile: false, monitored: false })).label).toBe('Not monitored')
		expect(movieStatus(movie({ hasFile: false, state: 'not_due' })).label).toBe('Not released yet')
		expect(movieNote(movie({ hasFile: false, state: 'not_due' }))).toBeNull()
	})

	it('calls a movie without a file missing, with how far it got', () => {
		const late = movie({ hasFile: false, state: 'wanted', missing: true, overdue: true })
		const coming = movie({ hasFile: false, state: 'downloading' })

		expect(movieStatus(late)).toEqual({ label: 'Missing', variant: 'destructive' })
		expect(movieNote(late)).toBe('Waiting for a search, longer than expected')
		expect(movieStatus(coming)).toEqual({ label: 'Downloading', variant: 'info' })
		expect(movieNote(coming)).toBe('Downloading')
	})

	it('leads to the page of a show, a season and a movie', () => {
		expect(showHref('sonarr', 12)).toBe('/healer/explain?app=sonarr&series=12')
		expect(showHref('sonarr', 12, 0)).toBe('/healer/explain?app=sonarr&series=12&season=0')
		expect(movieHref('radarr', 3)).toBe('/healer/explain?app=radarr&movie=3')
		expect(requestHref(request({}))).toBe('/healer/explain?app=sonarr&series=12')
		expect(requestHref(request({ mediaType: 'movie', app: 'radarr', mediaId: 3 }))).toBe(
			'/healer/explain?app=radarr&movie=3',
		)
		expect(requestHref(request({ mediaId: null }))).toBeNull()
	})

	it('says how a request stands now, not how far it once got', () => {
		const ongoing = request({ progress: progress({ airing: 'continuing' }) })
		const behind = request({ progress: progress({ absent: 1, latestMissing: true }) })

		expect(requestStatus(ongoing).label).toBe('Ongoing')
		expect(requestStatus(behind).label).toBe('Latest episode missing')
		expect(requestNote(behind)).toBe('9 of 10 aired episodes · S01E10 missing')
		expect(requestStatus(request({})).label).toBe('Ready to watch')
		expect(requestStatus(request({ stage: null })).label).toBe('Not started')
		expect(requestStatus(request({ stage: 'approved' })).label).toBe('Approved')
		expect(requestNote(request({}))).toBe('Nothing to do.')
	})

	it('lets an ending speak before anything else', () => {
		const declined = request({ ending: 'declined', progress: progress({ absent: 2 }) })

		expect(requestStatus(declined).label).toBe('Declined')
		expect(requestNote(declined)).toBe('It was declined in Seerr.')
		expect(requestNote(request({ ending: 'failed' }))).toContain('It failed in Seerr')
	})

	it('explains a finding, and still reads one it has not met', () => {
		expect(requestFinding('shown_pending')).toContain('Seerr still shows this request')
		expect(requestFinding('brand_new')).toBe('Brand new')
	})
})
