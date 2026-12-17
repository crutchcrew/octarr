import { describe, expect, it } from 'bun:test'

import {
	actionClass,
	completenessEcho,
	duration,
	echoed,
	explainEcho,
	explainHref,
	filtersEcho,
	incidentHref,
	incidentKey,
	incidentState,
	link,
	nextPageHref,
	permille,
	proposalState,
	reach,
	season,
	spoken,
	stage,
} from './healer'

describe('healer labels', () => {
	it('says a snake-case word as a sentence starts', () => {
		expect(spoken('no_metadata')).toBe('No metadata')
		expect(spoken('complete')).toBe('Complete')
		expect(spoken('')).toBe('')
	})

	it('gives every known answer of an app its own label', () => {
		expect(reach('up')).toEqual({ label: 'Answers', variant: 'success' })
		expect(reach('unauthorized').variant).toBe('destructive')
		expect(reach('something_new')).toEqual({ label: 'Something new', variant: 'neutral' })
	})

	it('marks a ghost row and a season nobody covers', () => {
		expect(link('ghost')).toEqual({
			label: 'Gone from the download client',
			variant: 'destructive',
		})
		expect(season('not_covered')).toEqual({
			label: 'Aired, not monitored',
			variant: 'warning',
		})
		expect(season('later')).toEqual({ label: 'Later', variant: 'neutral' })
	})

	it('writes thousandths as a percentage, held between none and all', () => {
		expect(permille(437)).toBe('43.7%')
		expect(permille(1000)).toBe('100%')
		expect(permille(-5)).toBe('0%')
		expect(permille(2000)).toBe('100%')
	})

	it('labels an incident’s state, a proposal’s class and a stage', () => {
		expect(incidentState('needs_decision')).toEqual({
			label: 'Needs a decision',
			variant: 'accent',
		})
		expect(incidentState('later')).toEqual({ label: 'Later', variant: 'neutral' })
		expect(actionClass('ESC').variant).toBe('destructive')
		expect(actionClass('A9')).toEqual({ label: 'A9', variant: 'neutral' })
		expect(stage('download_client')).toBe('Download client')
		expect(stage('elsewhere')).toBe('Elsewhere')
	})

	it('links an incident and an item with their keys escaped', () => {
		expect(incidentHref('season:1:2:F-S1')).toBe('/healer/incidents/season%3A1%3A2%3AF-S1')
		expect(explainHref('episode:1:2')).toBe('/healer/explain?key=episode%3A1%3A2')
	})

	it('renders only what the engine echoed back, as it echoed it', () => {
		const asked = new URLSearchParams({
			q: 'raw-credential-0001',
			type: 'episode',
			series: '4',
			incomplete: 'yes',
			ignored: 'x',
		})

		const explain = explainEcho({
			key: null,
			kind: 'episode',
			app: null,
			series: 4,
			season: null,
			episode: null,
			movie: null,
			q: '[redacted]',
		})

		const report = completenessEcho({
			app: null,
			series: 4,
			q: '[redacted]',
			incomplete: true,
			limit: 100,
			after: null,
		})

		expect(echoed(asked, explain).toString()).toBe('q=%5Bredacted%5D&type=episode&series=4')
		expect(echoed(asked, report).toString()).toBe('q=%5Bredacted%5D&series=4&incomplete=1')
		expect(echoed(asked).toString()).toBe('')
		expect(
			echoed(
				new URLSearchParams({ app: 'raw-credential-0001', status: 'all' }),
				filtersEcho({
					prioritize: false,
					status: 'all',
					cause: null,
					app: '[redacted]',
					stage: null,
					limit: 100,
				}),
			).toString(),
		).toBe('app=%5Bredacted%5D&status=all')
	})

	it('links an incident by its id', () => {
		expect(incidentHref(42)).toBe('/healer/incidents/42')
	})

	it('reads the incident key an address names, as its link wrote it', () => {
		expect(incidentKey(incidentHref('season:3:1:F-S1').split('/').at(-1))).toBe('season:3:1:F-S1')
		expect(incidentKey('season:3:1:F-S1')).toBe('season:3:1:F-S1')
		expect(incidentKey('%E0%A4%A')).toBe('%E0%A4%A')
		expect(incidentKey()).toBe('')
	})

	it('keeps every filter on the next page and starts it after the cursor', () => {
		const query = new URLSearchParams({ status: 'all', cause: 'F-S1', after: '1:old' })

		expect(nextPageHref('/healer/incidents', query, '5:season:1:1:F-S1')).toBe(
			'/healer/incidents?status=all&cause=F-S1&after=5%3Aseason%3A1%3A1%3AF-S1',
		)
		expect(nextPageHref('/healer/incidents', query, null)).toBeUndefined()
		expect(query.get('after')).toBe('1:old')
	})

	it('says a length of time in the largest unit that fits', () => {
		expect(duration(0)).toBe('1 minute')
		expect(duration(125 * 60_000)).toBe('2 hours')
		expect(duration(3 * 86_400_000 + 5)).toBe('3 days')
		expect(duration(86_400_000)).toBe('1 day')
	})

	it('says where a proposal stands once its decision is answered', () => {
		const words = [null, 'needs_decision', 'approved', 'denied', 'succeeded', 'something_new'].map(
			(word) => proposalState(word),
		)

		expect(words).toEqual([
			'Not proposed yet',
			'Waits for your decision',
			'Approved, not carried out yet',
			'Denied: nothing was changed',
			'Done',
			'Something new',
		])
	})
})
