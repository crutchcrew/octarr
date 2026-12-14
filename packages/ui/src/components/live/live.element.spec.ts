import { afterEach, describe, expect, it, jest, mock, spyOn } from 'bun:test'

import {
	addressOf,
	fakeEventSources,
	fragment,
	mountLive,
	setVisibility,
	settle,
} from './live.testing'

describe('oc-live', () => {
	afterEach(() => {
		document.body.replaceChildren()
		document.head.replaceChildren()
		setVisibility('visible')
		jest.useRealTimers()
		mock.restore()
	})

	it('opens one stream for all the regions of a page, and closes it with the last', () => {
		const sources = fakeEventSources()
		const first = mountLive('<p>One</p>', { stream: '/events/shared' })
		const second = mountLive('<p>Two</p>', { stream: '/events/shared' })

		first.remove()

		const afterFirst = sources[0]?.closed

		second.remove()

		expect(sources).toHaveLength(1)
		expect(sources[0]?.url).toBe('http://octarr.test/events/shared')
		expect(afterFirst).toBe(false)
		expect(sources[0]?.closed).toBe(true)
	})

	it('finds the stream at /api/v1/events, unless the page’s meta names another', () => {
		const sources = fakeEventSources()
		const live = mountLive('<p>One</p>')

		live.remove()
		live.removeAttribute('stream')
		document.body.append(live)
		live.remove()
		document.head.innerHTML = '<meta name="oc-live-stream" content="/elsewhere/events">'
		document.body.append(live)

		expect(sources.slice(1).map((source) => source.url)).toEqual([
			'http://octarr.test/api/v1/events',
			'http://octarr.test/elsewhere/events',
		])
	})

	it('opens no stream on another origin, and shows the region offline', () => {
		const sources = fakeEventSources()

		const live = mountLive('<p>One</p>', { stream: 'https://elsewhere.test/events' })

		expect(sources).toHaveLength(0)
		expect(live.dataset.state).toBe('offline')
	})

	it('hears a topic by a dotted prefix, any of several, and nothing else', () => {
		const sources = fakeEventSources()
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(fragment('<p>New</p>'))

		mountLive('<p>Old</p>', { topic: 'healer  downloads.queue' })
		sources[0]?.open()
		sources[0]?.change('heal', 'downloads', 'library.scans')

		const unheard = request.mock.calls.length

		sources[0]?.change('library', 'healer.incidents')

		expect(unheard).toBe(0)
		expect(request).toHaveBeenCalledTimes(1)
	})

	it('shows itself offline while the stream is down', () => {
		jest.useFakeTimers()
		spyOn(globalThis, 'fetch').mockResolvedValue(fragment('<p>New</p>'))

		const sources = fakeEventSources()
		const live = mountLive('<p>Old</p>')
		const connecting = live.dataset.state

		sources[0]?.fail()

		const down = live.dataset.state

		jest.advanceTimersByTime(1000)
		sources[1]?.open()

		expect(connecting).toBe('idle')
		expect(down).toBe('offline')
		expect(live.dataset.state).toBe('refreshing')
	})

	it('fetches once after the stream came back, on every region', () => {
		jest.useFakeTimers()

		const sources = fakeEventSources()
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(fragment('<p>New</p>'))

		mountLive('<p>One</p>', { stream: '/events/back', src: '/one' })
		mountLive('<p>Two</p>', { stream: '/events/back', src: '/two' })
		sources[0]?.open()

		const onFirstOpen = request.mock.calls.length

		sources[0]?.fail()
		jest.advanceTimersByTime(1000)
		sources[1]?.open()

		expect(onFirstOpen).toBe(0)
		expect(request.mock.calls.map(([url]) => addressOf(url))).toEqual([
			'http://octarr.test/one',
			'http://octarr.test/two',
		])
	})

	it('answers a burst of changes with one fetch on its way and one more after', async () => {
		const sources = fakeEventSources()
		const first = Promise.withResolvers<Response>()
		const second = Promise.withResolvers<Response>()

		const request = spyOn(globalThis, 'fetch')
			.mockReturnValueOnce(first.promise)
			.mockReturnValueOnce(second.promise)

		const live = mountLive('<p>Old</p>')

		sources[0]?.open()
		sources[0]?.change('downloads')
		sources[0]?.change('downloads')
		sources[0]?.change('downloads')
		sources[0]?.change('downloads')

		const onTheWay = request.mock.calls.length

		first.resolve(fragment('<p>First</p>'))
		await settle()

		const queued = request.mock.calls.length

		second.resolve(fragment('<p>Second</p>'))
		await settle()

		expect(onTheWay).toBe(1)
		expect(queued).toBe(2)
		expect(request).toHaveBeenCalledTimes(2)
		expect(live.innerHTML).toBe('<p>Second</p>')
	})

	it('fetches nothing while the page is hidden, and once when it shows again', () => {
		const sources = fakeEventSources()
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(fragment('<p>New</p>'))

		mountLive('<p>Old</p>')
		sources[0]?.open()
		setVisibility('hidden')
		sources[0]?.change('downloads')
		sources[0]?.change('downloads')

		const hidden = request.mock.calls.length

		setVisibility('visible')
		setVisibility('visible')

		expect(hidden).toBe(0)
		expect(request).toHaveBeenCalledTimes(1)
	})

	it('fetches nothing as the page shows again if nothing changed meanwhile', () => {
		const sources = fakeEventSources()
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(fragment('<p>New</p>'))

		mountLive('<p>Old</p>')
		sources[0]?.open()
		setVisibility('hidden')
		setVisibility('visible')

		expect(request).not.toHaveBeenCalled()
	})

	it('fetches at once when an action inside it is done', () => {
		fakeEventSources()

		const request = spyOn(globalThis, 'fetch').mockResolvedValue(fragment('<p>New</p>'))
		const live = mountLive('<p><button>Remove</button></p>')

		live
			.querySelector('button')
			?.dispatchEvent(new CustomEvent('oc-confirm-action:done', { bubbles: true }))

		expect(request).toHaveBeenCalledTimes(1)
	})

	it('drops the answer to a fetch it was taken off the page during', async () => {
		const sources = fakeEventSources()
		const answer = Promise.withResolvers<Response>()

		spyOn(globalThis, 'fetch').mockReturnValue(answer.promise)

		const live = mountLive('<p>Old</p>')

		sources[0]?.open()
		sources[0]?.change('downloads')
		live.remove()
		answer.resolve(fragment('<p>New</p>'))
		await settle()

		expect(live.innerHTML).toBe('<p>Old</p>')
	})

	it('is defined once, however often its module is asked for', async () => {
		const defined = customElements.get('oc-live')

		await import('./live.element')

		expect(customElements.get('oc-live')).toBe(defined)
	})
})
