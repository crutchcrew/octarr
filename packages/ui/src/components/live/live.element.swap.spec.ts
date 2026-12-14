import { afterEach, describe, expect, it, mock, spyOn } from 'bun:test'

import { addressOf, fakeEventSources, fragment, mountLive, settle } from './live.testing'

describe('oc-live swap', () => {
	afterEach(() => {
		document.body.replaceChildren()
		mock.restore()
	})

	it('fetches its fragment when its topic changes, and swaps it in', async () => {
		const sources = fakeEventSources()
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(fragment('<p>New</p>'))
		const live = mountLive('<p>Old</p>')
		const updated = mock<(event: Event) => void>()

		document.addEventListener('oc-live:updated', updated, { once: true })
		sources[0]?.open()
		sources[0]?.change('downloads')

		const during = [live.dataset.state, live.getAttribute('aria-busy')]

		await settle()

		const [url, init] = request.mock.calls[0] ?? []
		const headers = new Headers(init?.headers)

		expect(addressOf(url)).toBe('http://octarr.test/downloads/list-fragment')
		expect(headers.get('Accept')).toBe('text/html')
		expect(headers.get('Oc-Fragment')).toBe('1')
		expect(init?.credentials).toBe('same-origin')
		expect(during).toEqual(['refreshing', 'true'])
		expect(live.innerHTML).toBe('<p>New</p>')
		expect(live.dataset.state).toBe('idle')
		expect(live.hasAttribute('aria-busy')).toBe(false)
		expect(updated.mock.calls[0]?.[0]).toMatchObject({
			target: live,
			detail: { changed: true, partial: false },
		})
	})

	it('stops at a 401: the content stays, marked stale, and the stream is left', async () => {
		const sources = fakeEventSources()

		const request = spyOn(globalThis, 'fetch').mockResolvedValue(
			fragment('<form>Sign in</form>', { status: 401 }),
		)

		const live = mountLive('<p>Old</p>')

		sources[0]?.open()
		sources[0]?.change('downloads')
		await settle()
		sources[0]?.change('downloads')
		live.refresh()

		expect(live.innerHTML).toBe('<p>Old</p>')
		expect(live.dataset.state).toBe('stale')
		expect(sources[0]?.closed).toBe(true)
		expect(request).toHaveBeenCalledTimes(1)
	})

	it.each([
		['the server fails', () => fragment('<h1>Server error</h1>', { status: 500 })],
		['the route is gone', () => fragment('<h1>Not found</h1>', { status: 404 })],
		['the answer is not HTML', () => Response.json({ html: '<p>New</p>' })],
		[
			'the answer came by a redirect',
			() => Object.defineProperty(fragment('<form>Sign in</form>'), 'redirected', { value: true }),
		],
	])('keeps the old content when %s, marked stale until a fetch works', async (_what, answer) => {
		const sources = fakeEventSources()
		const request = spyOn(globalThis, 'fetch').mockResolvedValueOnce(answer())
		const live = mountLive('<p>Old</p>')

		sources[0]?.open()
		sources[0]?.change('downloads')
		await settle()

		const failed = [live.innerHTML, live.dataset.state]

		request.mockResolvedValueOnce(fragment('<p>New</p>'))
		sources[0]?.change('downloads')
		await settle()

		expect(failed).toEqual(['<p>Old</p>', 'stale'])
		expect(live.innerHTML).toBe('<p>New</p>')
		expect(live.dataset.state).toBe('idle')
	})

	it('keeps the old content when the request fails, marked stale', async () => {
		const sources = fakeEventSources()

		spyOn(globalThis, 'fetch').mockRejectedValue(new TypeError('Failed to fetch'))

		const live = mountLive('<p>Old</p>')

		sources[0]?.open()
		sources[0]?.change('downloads')
		await settle()

		expect(live.innerHTML).toBe('<p>Old</p>')
		expect(live.dataset.state).toBe('stale')
	})

	it.each([
		['on another origin', 'https://elsewhere.test/downloads'],
		['that is no address of a server', 'data:text/html,<p>Theirs</p>'],
		['that is empty', ''],
	])('never fetches a src %s', (_what, src) => {
		const sources = fakeEventSources()
		const request = spyOn(globalThis, 'fetch').mockResolvedValue(fragment('<p>Theirs</p>'))
		const live = mountLive('<p>Old</p>', { src })

		sources[0]?.open()
		sources[0]?.change('downloads')

		expect(request).not.toHaveBeenCalled()
		expect(live.innerHTML).toBe('<p>Old</p>')
		expect(live.dataset.state).toBe('stale')
	})

	it('keeps the focus, what was typed and an open details through a swap', async () => {
		const sources = fakeEventSources()

		spyOn(globalThis, 'fetch').mockResolvedValue(
			fragment(
				'<input id="note"><details id="more"><summary>More</summary>New</details><p>New</p>',
			),
		)

		const live = mountLive(
			'<input id="note"><details id="more"><summary>More</summary>Old</details><p>Old</p>',
		)

		const input = live.querySelector('input')
		const details = live.querySelector('details')

		input?.focus()

		if (input && details) {
			input.value = 'typed'
			details.open = true
		}

		sources[0]?.open()
		sources[0]?.change('downloads')
		await settle()

		expect(document.activeElement).toBe(input)
		expect(input?.value).toBe('typed')
		expect(live.querySelector('details')).toBe(details)
		expect(details?.open).toBe(true)
		expect(details?.textContent).toBe('MoreNew')
		expect(live.querySelector('p')?.textContent).toBe('New')
	})

	it('fetches again once the reader is done with what a swap left alone', async () => {
		const sources = fakeEventSources()

		const request = spyOn(globalThis, 'fetch')
			.mockResolvedValueOnce(fragment('<input id="note" class="new">'))
			.mockResolvedValueOnce(fragment('<input id="note" class="new">'))

		const live = mountLive('<input id="note">')
		const input = live.querySelector('input')
		const updates: unknown[] = []

		live.addEventListener('oc-live:updated', (event) => {
			updates.push(event instanceof CustomEvent ? event.detail : undefined)
		})
		input?.focus()
		sources[0]?.open()
		sources[0]?.change('downloads')
		await settle()

		const left = input?.className

		input?.blur()
		await settle()

		expect(left).toBe('')
		expect(request).toHaveBeenCalledTimes(2)
		expect(input?.className).toBe('new')
		expect(updates).toEqual([
			{ changed: false, partial: true },
			{ changed: true, partial: false },
		])
	})

	it('runs no script that a fragment brings', async () => {
		const sources = fakeEventSources()

		spyOn(globalThis, 'fetch').mockResolvedValue(
			fragment('<p>New</p><script>document.title = "ran"</script>'),
		)

		const live = mountLive('<p>Old</p>')

		document.title = 'untouched'
		sources[0]?.open()
		sources[0]?.change('downloads')
		await settle()

		expect(live.innerHTML).toBe('<p>New</p>')
		expect(document.title).toBe('untouched')
	})

	it('announces a change only when asked to, and only when something changed', async () => {
		const sources = fakeEventSources()

		spyOn(globalThis, 'fetch')
			.mockResolvedValueOnce(fragment('<p>New</p>'))
			.mockResolvedValueOnce(fragment('<p>New</p>'))
			.mockResolvedValueOnce(fragment('<p>New</p>'))

		const silent = mountLive('<p>Old</p>')

		sources[0]?.open()
		sources[0]?.change('downloads')
		await settle()

		const unasked = document.querySelector('[data-oc-live-announcer]')

		silent.remove()
		mountLive('<p>Old</p>', { announce: 'The downloads changed' })
		sources[1]?.open()
		sources[1]?.change('downloads')
		await settle()

		const region = document.querySelector('[data-oc-live-announcer]')
		const said = region?.firstChild

		sources[1]?.change('downloads')
		await settle()

		expect(unasked).toBeNull()
		expect(region?.getAttribute('role')).toBe('status')
		expect(region?.textContent).toBe('The downloads changed')
		expect(region?.firstChild).toBe(said)
	})
})
