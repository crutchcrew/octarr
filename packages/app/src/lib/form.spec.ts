import { describe, expect, it } from 'bun:test'

import { field, fields } from './form'

describe('form', () => {
	it('reads a text field, and nothing for a missing one or a file', () => {
		const form = new FormData()
		form.set('name', 'ci')
		form.set('upload', new Blob(['x']), 'x.txt')

		expect(field(form, 'name')).toBe('ci')
		expect(field(form, 'missing')).toBe('')
		expect(field(form, 'upload')).toBe('')
	})

	it('reads every value of a field that repeats, leaving out files and empty ones', () => {
		const form = new FormData()
		form.append('scope', 'read')
		form.append('scope', '')
		form.append('scope', new Blob(['x']), 'x.txt')
		form.append('scope', 'act:a1')

		expect(fields(form, 'scope')).toEqual(['read', 'act:a1'])
		expect(fields(form, 'missing')).toEqual([])
	})
})
