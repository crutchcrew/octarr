import { describe, expect, it } from 'bun:test'

import { createVariants, cx } from './class-names'

describe('class names', () => {
	it('joins class names and skips falsy ones', () => {
		expect(cx('flex', false, undefined, 'gap-2')).toBe('flex gap-2')
	})

	it('lets a later class win over an earlier one for the same property', () => {
		expect(cx('px-2 py-1', 'px-4')).toBe('py-1 px-4')
	})

	it('applies default and chosen variants', () => {
		const button = createVariants('inline-flex', {
			variants: { size: { sm: 'h-8 px-2', md: 'h-10 px-4' } },
			defaultVariants: { size: 'md' },
		})

		expect(button()).toBe('inline-flex h-10 px-4')
		expect(button({ size: 'sm' })).toBe('inline-flex h-8 px-2')
	})

	it('lets a class passed to a variant call override the variant', () => {
		const button = createVariants('inline-flex', {
			variants: { size: { md: 'h-10 px-4' } },
			defaultVariants: { size: 'md' },
		})

		expect(button({ class: 'px-6' })).toBe('inline-flex h-10 px-6')
	})
})
