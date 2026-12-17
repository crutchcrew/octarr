import { describe, expect, it } from 'bun:test'

import type { QueueRow } from '@octarr/core/api/healer-queue'

import { collapse, downloads, rowStatus, stuck, transferHref } from './queue'

/** A queue row that downloads as it should, with what a test says about it. */
function row(over: Partial<QueueRow>): QueueRow {
	return {
		itemKey: 'sonarr:episode:7',
		incidentId: null,
		app: 'sonarr',
		id: 7,
		kind: 'episode',
		title: 'Show.S01E01.1080p',
		item: 'Show S01E01',
		status: 'downloading',
		trackedState: 'downloading',
		trackedStatus: 'ok',
		link: 'joined',
		unknownSeries: false,
		transfer: null,
		cause: null,
		causeTitle: null,
		messages: [],
		firstSeenAt: 1000,
		absentReads: 0,
		...over,
	}
}

describe('healer queue', () => {
	it('says a repeated message once, with how often it came, the most repeated first', () => {
		const said = collapse([
			'Sample file',
			' Unable to parse file ',
			'Unable to parse file',
			'',
			'Unable to parse file',
		])

		expect(said).toEqual([
			{ text: 'Unable to parse file', count: 3 },
			{ text: 'Sample file', count: 1 },
		])
	})

	it('counts a season pack as one download, led by the row that is stuck', () => {
		const pack = {
			reference: 't0123456789abcdef',
			client: 'qbittorrent',
			id: 'hash',
			name: 'Show.S01.1080p',
			state: 'downloading',
			progress: 500,
			seeds: 4,
			lastProgressAt: 1000,
		}

		const first = row({ id: 1, item: 'Show S01E01', transfer: pack })
		const blocked = row({ id: 2, item: 'Show S01E02', transfer: pack, incidentId: 9 })
		const alone = row({ id: 3, item: 'Other S02E01' })
		const elsewhere = row({ id: 4, app: 'radarr', transfer: pack })

		const folded = downloads([first, blocked, alone, elsewhere])

		expect(folded).toEqual([
			{ row: blocked, rest: [first] },
			{ row: alone, rest: [] },
			{ row: elsewhere, rest: [] },
		])
	})

	it("reads the app's own state however it writes it", () => {
		expect(rowStatus(row({ trackedState: 'ImportBlocked' }))).toEqual({
			label: 'Import blocked',
			variant: 'destructive',
		})
		expect(rowStatus(row({ trackedState: 'import_pending' })).label).toBe('Waiting to import')
		expect(rowStatus(row({ trackedState: 'brand_new' }))).toEqual({
			label: 'Brand new',
			variant: 'neutral',
		})
	})

	it('shows how far a download is when the client knows', () => {
		const transfer = {
			reference: 't0123456789abcdef',
			client: 'torrents',
			id: 'abc',
			name: 'Show.S01E01.1080p',
			state: 'downloading',
			progress: 425,
			seeds: 4,
			lastProgressAt: 2000,
		}

		expect(rowStatus(row({})).label).toBe('Downloading')
		expect(rowStatus(row({ transfer })).label).toMatch(/^Downloading 42/u)
	})

	it('says before anything else that a download is gone or belongs to nothing', () => {
		expect(rowStatus(row({ link: 'ghost', trackedState: 'ImportBlocked' })).label).toBe(
			'Download is gone',
		)
		expect(rowStatus(row({ unknownSeries: true })).label).toBe('Not in the library')
	})

	it('takes for stuck whatever has a problem, and nothing that only waits its turn', () => {
		expect(stuck(row({}))).toBe(false)
		expect(stuck(row({ trackedState: 'importPending' }))).toBe(false)
		expect(stuck(row({ trackedState: 'importBlocked' }))).toBe(true)
		expect(stuck(row({ cause: 'F-I2' }))).toBe(true)
		expect(stuck(row({ incidentId: 4 }))).toBe(true)
		expect(stuck(row({ link: 'ghost' }))).toBe(true)
	})

	it('leads to a download by its reference', () => {
		expect(transferHref('t0123456789abcdef')).toBe('/downloads?reference=t0123456789abcdef')
	})
})
