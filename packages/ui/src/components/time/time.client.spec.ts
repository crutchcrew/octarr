import { afterEach, describe, expect, it, jest, mock, setSystemTime } from 'bun:test'

import { unwatch, watch, type Ticking } from './time.client'

const NOW = Date.parse('2026-12-14T12:00:00Z')

describe('time ticker', () => {
	afterEach(() => {
		jest.useRealTimers()
	})

	it('looks at the time that joins, not at every one again', () => {
		jest.useFakeTimers()
		setSystemTime(new Date(NOW))

		let reads = 0

		const tick = mock<Ticking['tick']>()

		const items = Array.from({ length: 50 }, (_item, index): Ticking => ({
			get due() {
				reads += 1

				return NOW + 60_000 + index
			},
			tick,
		}))

		for (const item of items) {
			watch(item)
		}

		const joining = reads
		const timers = jest.getTimerCount()

		for (const item of items) {
			unwatch(item)
		}

		jest.advanceTimersByTime(120_000)

		expect(joining).toBeLessThanOrEqual(150)
		expect(timers).toBe(1)
		expect(tick).not.toHaveBeenCalled()
	})

	it('moves the timer for a time that is due sooner, and ticks each at its moment', () => {
		jest.useFakeTimers()
		setSystemTime(new Date(NOW))

		const late = { due: NOW + 60_000, tick: mock<Ticking['tick']>() }
		const soon = { due: NOW + 1000, tick: mock<Ticking['tick']>() }

		watch(late)
		watch(soon)
		jest.advanceTimersByTime(1000)

		const atFirst = [soon.tick.mock.calls.length, late.tick.mock.calls.length]

		jest.advanceTimersByTime(59_000)
		unwatch(late)
		unwatch(soon)

		expect(atFirst).toEqual([1, 0])
		expect(late.tick).toHaveBeenCalledTimes(1)
		expect(late.tick).toHaveBeenCalledWith(NOW + 60_000)
	})
})
