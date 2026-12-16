import { describe, expect, it } from 'bun:test'

import type { MappingView } from '#/server/engine/api/healer-mapping'

import {
	duration,
	fileOf,
	mappingHref,
	problemMessage,
	replacesAny,
	submissionOf,
	targetOf,
	withChoices,
} from './mapping'

function view(): MappingView {
	return {
		id: 'r1',
		decisionId: 'd1',
		status: 'open',
		answerable: true,
		release: 'Paper.Lanterns.Reels',
		fingerprint: 'print',
		files: [
			{
				id: 'f1',
				path: 'Paper.Lanterns.Reels/amber.mkv',
				size: 1_610_612_736,
				durationSeconds: 2640,
				audioTracks: 2,
				audioLanguages: [],
				tier: 7,
				confident: false,
				proposed: '101',
				flags: ['multi-episode', 'unknown'],
				note: null,
			},
			{
				id: 'f2',
				path: 'Paper.Lanterns.Reels/cobalt.mkv',
				size: 10,
				durationSeconds: null,
				audioTracks: null,
				audioLanguages: ['English'],
				tier: 3,
				confident: true,
				proposed: null,
				flags: [],
				note: 'Shorter than the others.',
			},
		],
		targets: [
			{
				value: '101',
				label: 'S01E01 · Harbor Lights',
				group: 'Season 1',
				episodes: ['101'],
				replaces: false,
			},
			{
				value: '102+103',
				label: 'S01E02–E03',
				group: '',
				episodes: ['102', '103'],
				replaces: true,
			},
		],
		conflicts: [],
		createdAt: 0,
	}
}

describe('mapping page helpers', () => {
	it('reads a file as the table shows it', () => {
		const [shown, other] = view().files.map(fileOf)

		expect(shown).toEqual({
			id: 'f1',
			path: 'Paper.Lanterns.Reels/amber.mkv',
			size: '1.5 GB',
			duration: '44 min',
			flags: ['multi-episode'],
			tier: 7,
			confidence: 'low',
			note: '2 audio tracks.',
			proposed: '101',
		})
		expect(other.note).toBe('Shorter than the others. Audio: English.')
		expect(other.proposed).toBeUndefined()
		expect(other.confidence).toBe('high')
	})

	it('lists the episodes of a target only when it stands for several', () => {
		const [single, double] = view().targets.map(targetOf)

		expect(single).toEqual({ value: '101', label: 'S01E01 · Harbor Lights', group: 'Season 1' })
		expect(double.episodes).toEqual(['102', '103'])
		expect(double.label).toBe('S01E02–E03 (replaces its file)')
		expect(double.group).toBeUndefined()
		expect(replacesAny(view())).toBe(true)
	})

	it('writes a length in minutes and hours', () => {
		expect(duration(20)).toBe('1 min')
		expect(duration(2640)).toBe('44 min')
		expect(duration(5220)).toBe('1 h 27 min')
		expect(duration(7200)).toBe('2 h')
	})

	it('skips a file the form left out and keeps what it chose', () => {
		const form = new FormData()
		form.set('fingerprint', 'print')
		form.set('target[f1]', '102+103')
		form.set('target[other]', '101')

		const submission = submissionOf(form, view())

		expect(submission).toEqual({ fingerprint: 'print', mapping: { f1: '102+103', f2: 'skip' } })
		expect(withChoices(view(), submission).files.map((file) => file.proposed)).toEqual([
			'102+103',
			null,
		])
	})

	it('names the file a problem is about', () => {
		const message = problemMessage(
			{ kind: 'duplicate', file: 'f2', episode: 101, message: 'Another file has this episode.' },
			view(),
		)

		expect(message).toBe('Paper.Lanterns.Reels/cobalt.mkv: Another file has this episode.')
	})

	it('links only a reviewed import to its review page', () => {
		expect(mappingHref({ service: 'healer', playbook: 'import-reviewed', id: 'd 1' })).toBe(
			'/healer/mapping?decision=d+1',
		)
		expect(mappingHref({ service: 'healer', playbook: 'import-files', id: 'd1' })).toBeNull()
	})
})
