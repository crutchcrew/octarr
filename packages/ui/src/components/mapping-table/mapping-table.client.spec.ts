import { describe, expect, it } from 'bun:test'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

import {
	describeSummary,
	episodesOf,
	fieldName,
	isSkip,
	review,
	SKIP,
	tableId,
} from './mapping-table.client'

describe('mapping table checks', () => {
	it('reads an option as its own episode, or as the episodes it lists', () => {
		const single = episodesOf('101')
		const multi = episodesOf('103+104', ' 103  104 103 ')
		const blank = episodesOf('105', null)

		expect(single).toEqual(['101'])
		expect(multi).toEqual(['103', '104'])
		expect(blank).toEqual(['105'])
	})

	it('reads a skip, or an empty value, as no episode at all', () => {
		expect(episodesOf(SKIP, '101')).toEqual([])
		expect(episodesOf('')).toEqual([])
		expect(isSkip(SKIP)).toBe(true)
		expect(isSkip('101')).toBe(false)
	})

	it('names each field after its file', () => {
		expect(fieldName('target', 'f1')).toBe('target[f1]')
	})

	it('finds no conflict when every file has its own episode', () => {
		const result = review([
			{ id: 'a', value: '101', proposed: '101', episodes: ['101'] },
			{ id: 'b', value: '102', proposed: '102', episodes: ['102'] },
		])

		expect([...result.conflicts]).toEqual([])
		expect(result.summary).toEqual({ mapped: 2, skipped: 0, conflicts: 0, invalid: 0, modified: 0 })
		expect(result.approvable).toBe(true)
	})

	it('marks every file that shares an episode', () => {
		const result = review([
			{ id: 'a', value: '101', proposed: '101', episodes: ['101'] },
			{ id: 'b', value: '101', proposed: '102', episodes: ['101'] },
			{ id: 'c', value: '101', proposed: SKIP, episodes: ['101'] },
			{ id: 'd', value: '103', proposed: '103', episodes: ['103'] },
		])

		expect([...result.conflicts].toSorted()).toEqual(['a', 'b', 'c'])
		expect([...result.dirty].toSorted()).toEqual(['b', 'c'])
		expect(result.approvable).toBe(false)
	})

	it('catches a single episode inside a multi-episode choice', () => {
		const result = review([
			{ id: 'a', value: '103+104', proposed: '103+104', episodes: ['103', '104'] },
			{ id: 'b', value: '104', proposed: '104', episodes: ['104'] },
			{ id: 'c', value: '102', proposed: '102', episodes: ['102'] },
		])

		expect([...result.conflicts].toSorted()).toEqual(['a', 'b'])
		expect(result.summary.conflicts).toBe(2)
	})

	it('never counts skipped files as a conflict, and needs one mapped file to approve', () => {
		const result = review([
			{ id: 'a', value: SKIP, proposed: '101', episodes: [] },
			{ id: 'b', value: SKIP, proposed: SKIP, episodes: [] },
		])

		expect(result.summary).toEqual({ mapped: 0, skipped: 2, conflicts: 0, invalid: 0, modified: 1 })
		expect(result.approvable).toBe(false)
	})

	it('does not count a file twice that lists an episode twice', () => {
		const result = review([{ id: 'a', value: 'x', proposed: 'x', episodes: ['101', '101'] }])

		expect(result.conflicts.size).toBe(0)
	})

	it('says the counts, and what stands in the way of approving', () => {
		const clean = describeSummary({ mapped: 3, skipped: 1, conflicts: 0, invalid: 0, modified: 0 })

		const changed = describeSummary({
			mapped: 3,
			skipped: 1,
			conflicts: 0,
			invalid: 0,
			modified: 2,
		})

		const conflicting = describeSummary({
			mapped: 3,
			skipped: 0,
			conflicts: 2,
			invalid: 0,
			modified: 1,
		})

		const empty = describeSummary({ mapped: 0, skipped: 2, conflicts: 0, invalid: 0, modified: 0 })

		expect(clean).toBe('3 mapped, 1 skipped.')
		expect(changed).toBe('3 mapped, 1 skipped, 2 changed.')
		expect(conflicting).toBe(
			'3 mapped, 0 skipped, 2 in conflict, 1 changed. 2 files share an episode: choose another episode or skip a file.',
		)
		expect(empty).toBe('0 mapped, 2 skipped. Map at least one file to approve.')
	})

	it('reads an option as its own value only when it lists no episodes at all', () => {
		const missing = episodesOf('105', null)
		const empty = episodesOf('105', '')
		const blank = episodesOf('105', '   ')
		const garbled = episodesOf('103+104', '103 <104>')

		expect(missing).toEqual(['105'])
		expect(empty).toBeUndefined()
		expect(blank).toBeUndefined()
		expect(garbled).toBeUndefined()
	})

	it('holds approval while an option’s episodes cannot be read', () => {
		const result = review([
			{ id: 'a', value: '101', proposed: '101', episodes: ['101'] },
			{ id: 'b', value: 'broken', proposed: '102', episodes: undefined },
		])

		expect([...result.invalid]).toEqual(['b'])
		expect(result.summary).toEqual({ mapped: 1, skipped: 0, conflicts: 0, invalid: 1, modified: 1 })
		expect(result.approvable).toBe(false)
		expect(describeSummary(result.summary)).toBe(
			'1 mapped, 0 skipped, 1 unreadable, 1 changed. 1 file has an episode list that cannot be read: choose another option.',
		)
	})

	it('gives every table its own id unless one is given', () => {
		const first = tableId()
		const second = tableId()

		expect(first).toStartWith('mapping-table-')
		expect(first).not.toBe(second)
		expect(tableId('decision-7')).toBe('decision-7')
	})

	it('renders the table’s reset as a plain button, hidden until the element upgrades', () => {
		const source = readFileSync(join(import.meta.dirname, 'mapping-table.astro'), 'utf8')
		const reset = /<Button(?<attributes>[^>]*)data-mapping-reset/u.exec(source)?.groups?.attributes

		expect(reset).toContain('type="button"')
		expect(reset).toContain(' hidden ')
		expect(source).toContain('const id = tableId(givenId ?? undefined)')
	})
})
