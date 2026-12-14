import { afterEach, describe, expect, it, jest, setSystemTime, spyOn } from 'bun:test'

import './time.element'

const NOW = Date.parse('2026-12-14T12:00:00Z')

/* The clock stands at `NOW` and moves only when a test advances the timers. */
function freeze(): void {
	jest.useFakeTimers()
	setSystemTime(new Date(NOW))
}

/* Puts the server's markup for a time `age` ms back on the page, where it upgrades. */
function mount(age: number, format?: string): HTMLTimeElement {
	const host = document.createElement('oc-time')
	const time = document.createElement('time')

	if (format !== undefined) {
		host.setAttribute('format', format)
	}

	time.setAttribute('datetime', new Date(NOW - age).toISOString())
	time.textContent = 'the server’s text'
	host.append(time)
	document.body.append(host)

	return time
}

function setVisibility(state: 'visible' | 'hidden'): void {
	Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
	document.dispatchEvent(new Event('visibilitychange'))
}

/* Lets the mutation observer deliver what it saw. */
async function settle(): Promise<void> {
	await Promise.resolve()
	await Promise.resolve()
}

describe('oc-time', () => {
	afterEach(() => {
		document.body.replaceChildren()
		setVisibility('visible')
		jest.useRealTimers()
	})

	it('turns the server’s date into how long ago it was, and keeps the date as the title', () => {
		freeze()

		const time = mount(180_000)

		expect(time.textContent).toBe('3 minutes ago')
		expect(time.title).toStartWith('Monday, December 14, 2026')
		expect(time.title).toContain('11:57:00')
		expect(time.getAttribute('datetime')).toBe('2026-12-14T11:57:00.000Z')
	})

	it('shows the date and time, or the time passed, when the format says so', () => {
		freeze()

		const absolute = mount(180_000, 'absolute')
		const duration = mount(180_000, 'duration')

		expect(absolute.textContent).toStartWith('Dec 14, 2026')
		expect(absolute.textContent).toContain('11:57')
		expect(duration.textContent).toBe('3m 0s')
	})

	it('follows a format that changes', () => {
		freeze()

		const time = mount(180_000)

		time.parentElement?.setAttribute('format', 'duration')

		expect(time.textContent).toBe('3m 0s')
	})

	it('speaks the language of the page around it', () => {
		freeze()
		document.body.lang = 'de'

		const time = mount(180_000)

		document.body.removeAttribute('lang')

		expect(time.textContent).toBe('vor 3 Minuten')
	})

	it('leaves the server’s text when the time cannot be read', () => {
		freeze()

		const time = mount(180_000)

		time.setAttribute('datetime', 'not a date')
		time.textContent = 'the server’s text'
		time.parentElement?.setAttribute('format', 'duration')

		expect(time.textContent).toBe('the server’s text')
	})

	it('runs one timer for every time on the page, and none without one', () => {
		freeze()

		const first = mount(12_000)
		const second = mount(180_000)
		const shared = jest.getTimerCount()

		first.parentElement?.remove()

		const one = jest.getTimerCount()

		second.parentElement?.remove()

		expect(shared).toBe(1)
		expect(one).toBe(1)
		expect(jest.getTimerCount()).toBe(0)
	})

	it('runs no timer for a time that never changes', () => {
		freeze()

		mount(180_000, 'absolute')

		expect(jest.getTimerCount()).toBe(0)
	})

	it('ticks as often as its age asks for', () => {
		freeze()

		const seconds = mount(12_000)
		const minutes = mount(180_000)
		const hours = mount(5 * 3_600_000)

		jest.advanceTimersByTime(1000)

		const afterSecond = [seconds.textContent, minutes.textContent, hours.textContent]

		jest.advanceTimersByTime(59_000)

		const afterMinute = [seconds.textContent, minutes.textContent, hours.textContent]

		jest.advanceTimersByTime(59 * 60_000)

		expect(afterSecond).toEqual(['13 seconds ago', '3 minutes ago', '5 hours ago'])
		expect(afterMinute).toEqual(['1 minute ago', '4 minutes ago', '5 hours ago'])
		expect(hours.textContent).toBe('6 hours ago')
	})

	it('changes a text at the moment it is due, with no drift', () => {
		freeze()

		const time = mount(180_000)

		jest.advanceTimersByTime(59_999)

		const early = time.textContent

		jest.advanceTimersByTime(1)

		const onTime = time.textContent

		jest.advanceTimersByTime(60_000)

		expect(early).toBe('3 minutes ago')
		expect(onTime).toBe('4 minutes ago')
		expect(time.textContent).toBe('5 minutes ago')
	})

	it('stops while the page is hidden and catches up when it shows again', () => {
		freeze()

		const time = mount(12_000)

		setVisibility('hidden')

		const hidden = jest.getTimerCount()

		jest.advanceTimersByTime(300_000)

		const stale = time.textContent

		setVisibility('visible')

		expect(hidden).toBe(0)
		expect(stale).toBe('12 seconds ago')
		expect(time.textContent).toBe('5 minutes ago')
		expect(jest.getTimerCount()).toBe(1)
	})

	it('writes its own text again after something else wrote the server’s back', async () => {
		freeze()

		const time = mount(180_000)

		time.textContent = 'Dec 14, 2026 at 11:57 AM UTC'
		await settle()

		expect(time.textContent).toBe('3 minutes ago')
	})

	it('follows a `datetime` that changes', async () => {
		freeze()

		const time = mount(180_000)

		time.setAttribute('datetime', new Date(NOW - 7_200_000).toISOString())
		await settle()

		expect(time.textContent).toBe('2 hours ago')
	})

	it('shows the value itself once it is no date, in place of words made for the old one', async () => {
		freeze()

		const time = mount(180_000)

		time.setAttribute('datetime', 'next Tuesday')
		await settle()

		expect(time.textContent).toBe('next Tuesday')
		expect(time.hasAttribute('title')).toBe(false)
	})

	it('says the time is unknown once its value is gone, and reads a new one again', async () => {
		freeze()

		const time = mount(180_000)

		time.removeAttribute('datetime')
		await settle()

		const gone = time.textContent

		time.setAttribute('datetime', new Date(NOW - 7_200_000).toISOString())
		await settle()

		expect(gone).toBe('Unknown time')
		expect(time.textContent).toBe('2 hours ago')
	})

	it('passes over the changes it made itself', async () => {
		freeze()

		const time = mount(3_570_000)
		const host = time.closest('oc-time')

		await settle()

		const tick = host ? spyOn(host, 'tick') : undefined

		jest.advanceTimersByTime(30_000)
		await settle()

		expect(time.textContent).toBe('1 hour ago')
		expect(tick).toHaveBeenCalledTimes(1)
	})

	it('is defined once, however often its module is asked for', async () => {
		const defined = customElements.get('oc-time')

		await import('./time.element')

		expect(customElements.get('oc-time')).toBe(defined)
	})
})
