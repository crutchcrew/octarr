import { describe, expect, it } from 'bun:test'

import { link, permille, reach, season, spoken } from './healer'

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
		expect(link('ghost')).toEqual({ label: 'Ghost', variant: 'destructive' })
		expect(season('not_covered')).toEqual({ label: 'Not covered', variant: 'warning' })
		expect(season('later')).toEqual({ label: 'Later', variant: 'neutral' })
	})

	it('writes thousandths as a percentage, held between none and all', () => {
		expect(permille(437)).toBe('43.7%')
		expect(permille(1000)).toBe('100%')
		expect(permille(-5)).toBe('0%')
		expect(permille(2000)).toBe('100%')
	})
})
