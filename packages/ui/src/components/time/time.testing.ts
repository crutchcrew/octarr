import { jest, setSystemTime } from 'bun:test'

import './time.element'

export const NOW = Date.parse('2026-12-14T12:00:00Z')

/* The clock stands at `NOW` and moves only when a test advances the timers. */
export function freeze(): void {
	jest.useFakeTimers()
	setSystemTime(new Date(NOW))
}

/* Puts the server's markup for a time `age` ms back on the page, where it upgrades. */
export function mount(age: number, format?: string): HTMLTimeElement {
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

/** Shows or hides the page, as switching tabs does. */
export function setVisibility(state: 'visible' | 'hidden'): void {
	Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
	document.dispatchEvent(new Event('visibilitychange'))
}

/* Lets the mutation observer deliver what it saw. */
export async function settle(): Promise<void> {
	await Promise.resolve()
	await Promise.resolve()
}
