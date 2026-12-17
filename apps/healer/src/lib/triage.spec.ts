import { describe, expect, it } from 'bun:test'

import type { IncidentRow } from '@octarr/core/api/healer-overview'

import { affects, causeName, incidentGroups, nextStep, subject, urgent } from './triage'

/** An open incident of the overview, with what a test says about it. */
function incident(over: Partial<IncidentRow>): IncidentRow {
	return {
		id: 1,
		key: 'F-I0:download',
		cause: 'F-I0',
		causeTitle: 'Completed but not imported',
		state: 'open',
		priority: 'normal',
		items: 1,
		scope: 'download [redacted]',
		proposal: '',
		evidence: [],
		since: 5000,
		lastSeenAt: 9000,
		...over,
	}
}

describe('healer triage', () => {
	it('names a cause in plain words, and keeps the engine title for one it has not met', () => {
		expect(causeName('F-C6', 'Service down')).toBe("An app doesn't answer")
		expect(causeName('F-Z99', 'Something new')).toBe('Something new')
		expect(causeName(null, 'No cause')).toBe('No cause')
	})

	it('says what an incident is about without the hidden hash', () => {
		expect(subject('service download_client')).toBe('Download client')
		expect(subject('service something_else')).toBe('Something else')
		expect(subject('download [redacted]', 'Severance')).toBe('Severance')
		expect(subject('download [redacted]', '')).toBe('A download')
		expect(subject('season_pack')).toBe('Season pack')
	})

	it('counts what an incident holds up after what it is about', () => {
		expect(affects({ scope: 'service sonarr', example: null, items: 0 })).toBe('Sonarr')
		expect(affects({ scope: 'download [redacted]', example: 'Dune', items: 1 })).toBe(
			'Dune · 1 item',
		)
		expect(affects({ scope: 'download [redacted]', example: null, items: 12 })).toBe(
			'A download · 12 items',
		)
	})

	it('advises by the cause first, then by the stage, then in general', () => {
		expect(nextStep('F-Q7', 'download_client')).toContain('Reconnect the VPN')
		expect(nextStep('F-Z99', 'search')).toContain('why each release was rejected')
		expect(nextStep('F-Z99', 'elsewhere')).toBe(
			'Open the affected items to see what each one waits for.',
		)
	})

	it('puts first what waits for a person', () => {
		expect(urgent({ state: 'open', priority: 'immediate' })).toBe(true)
		expect(urgent({ state: 'needs_decision', priority: 'normal' })).toBe(true)
		expect(urgent({ state: 'escalated', priority: 'normal' })).toBe(true)
		expect(urgent({ state: 'acting', priority: 'normal' })).toBe(false)
	})

	it('folds the incidents of one cause into one line that leads to all of them', () => {
		const groups = incidentGroups([
			incident({ id: 1, items: 2, since: 5000 }),
			incident({ id: 2, items: 3, since: 4000, state: 'needs_decision' }),
			incident({ id: 3, cause: 'F-C6', causeTitle: 'Service down', items: 40 }),
		])

		expect(groups).toHaveLength(2)
		expect(groups[0]).toEqual({
			cause: 'F-I0',
			title: 'Download finished but was not imported',
			href: '/healer/incidents?cause=F-I0',
			count: 2,
			items: 5,
			urgent: true,
			since: 4000,
		})
		expect(groups[1]?.href).toBe('/healer/incidents/3')
		expect(groups[1]?.count).toBe(1)
	})

	it('orders what is not urgent by how much it holds up', () => {
		const groups = incidentGroups([
			incident({ id: 1, cause: 'F-Q1', items: 1 }),
			incident({ id: 2, cause: 'F-L7', items: 9 }),
		])

		expect(groups.map((group) => group.cause)).toEqual(['F-L7', 'F-Q1'])
	})
})
