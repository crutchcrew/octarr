import { describe, expect, it } from 'bun:test'

import { shown, spokenWait, UNITS, WAITS, waitsOf } from './waits'

/** The settings form as a browser posts it, every wait at `value` of `unit`. */
function posted(value: string, unit: string): FormData {
	const form = new FormData()

	for (const wait of WAITS) {
		form.set(wait.name, value)
		form.set(`${wait.name}Unit`, unit)
	}

	return form
}

describe('healer waits', () => {
	it('shows a wait in the largest unit that divides it', () => {
		expect(shown(2880)).toEqual({ value: 2, unit: 'days' })
		expect(shown(360)).toEqual({ value: 6, unit: 'hours' })
		expect(shown(90)).toEqual({ value: 90, unit: 'minutes' })
		expect(shown(0)).toEqual({ value: 0, unit: 'minutes' })
	})

	it('says a wait in words, in the singular for one', () => {
		expect([spokenWait(1440), spokenWait(360), spokenWait(1)]).toEqual([
			'1 day',
			'6 hours',
			'1 minute',
		])
	})

	it('reads every wait of a posted form in minutes', () => {
		const asked = waitsOf(posted('2', 'hours'))

		expect(asked.ok).toBe(true)
		expect(asked.ok ? Object.keys(asked.value).toSorted() : []).toEqual(
			WAITS.map((wait) => wait.name).toSorted(),
		)
		expect(asked.ok ? asked.value.firstSearch : 0).toBe(120)
	})

	it('names the field that is not a whole number above zero', () => {
		const form = posted('3', 'days')

		form.set('stalled', '1.5')

		expect(waitsOf(form)).toEqual({
			ok: false,
			message: 'Stalled download: enter a whole number above zero.',
		})
		expect(waitsOf(posted('0', 'hours')).ok).toBe(false)
		expect(waitsOf(posted('2', 'weeks')).ok).toBe(false)
	})

	it('takes no wait longer than thirty days', () => {
		expect(waitsOf(posted('30', 'days')).ok).toBe(true)
		expect(waitsOf(posted('31', 'days'))).toEqual({
			ok: false,
			message: 'First search: at most 30 days.',
		})
	})

	it('offers the units the largest first, so the first that divides is the largest', () => {
		expect(UNITS.map((unit) => unit.minutes)).toEqual([1440, 60, 1])
	})
})
