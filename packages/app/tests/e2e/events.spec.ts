import { expect, test, type Page } from '@playwright/test'

import { setUp, signIn } from './account'

interface Opened {
	status: number
	contentType: string | null
	/** What the stream said within the time given, as text. */
	text: string
}

/**
 * Opens the event stream from the page, as the live regions' reader does (`fetch`, never a
 * redirect), reads it until `until` shows up in it or the time runs out, and lets go of it.
 * `publish` is posted to the events page once the stream is open, to make a change.
 */
async function readStream(page: Page, until: string, publish = false): Promise<Opened> {
	return page.evaluate(
		async (wanted) => {
			const controller = new AbortController()

			const response = await fetch('/api/v1/events', {
				headers: { Accept: 'text/event-stream' },
				redirect: 'error',
				signal: controller.signal,
			})

			const opened = {
				status: response.status,
				contentType: response.headers.get('Content-Type'),
				text: '',
			}

			if (!response.ok || response.body === null) {
				opened.text = await response.text()

				return opened
			}

			const deadline = setTimeout(() => {
				controller.abort()
			}, 5000)

			let posting: Promise<unknown> | undefined

			try {
				for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
					opened.text += chunk

					if (wanted.publish) {
						posting ??= fetch('/account/events', { method: 'POST' })
					}

					if (opened.text.includes(wanted.until)) {
						break
					}
				}
			} catch {
				// Aborted: the time ran out, and what came is what there is
			} finally {
				clearTimeout(deadline)
				controller.abort()
			}

			await posting

			return opened
		},
		{ until, publish },
	)
}

function helloVersion(text: string): number {
	const version = /^event: hello\ndata: \{"version":(?<version>\d+)\}\n\n/u.exec(text)?.groups
		?.version

	if (version === undefined) {
		throw new Error(`No hello in ${JSON.stringify(text)}`)
	}

	return Number(version)
}

// A server and a database of its own for the file: the first test makes the account
test.describe('events', () => {
	test.describe.configure({ mode: 'serial' })

	test('a signed-out stream is 401, and so is a signed-out fragment', async ({ page }) => {
		await setUp(page)
		await page.context().clearCookies()
		await page.goto('/login')

		const stream = await readStream(page, 'hello')

		const fragment = await page.request.get('/account/events', {
			headers: { 'Oc-Fragment': '1' },
			maxRedirects: 0,
		})

		expect(stream.status).toBe(401)
		expect(stream.text).toContain('signed out')
		expect(fragment.status()).toBe(401)
		expect(fragment.headers().location).toBeUndefined()
		expect(await fragment.text()).toBe('')
	})

	test('every page says the version, and the stream starts from it', async ({ page }) => {
		await signIn(page)

		const meta = await page.locator('meta[name="oc-live-version"]').getAttribute('content')
		const stream = await readStream(page, '\n\n')

		expect(meta).toMatch(/^\d+$/u)
		expect(stream.status).toBe(200)
		expect(stream.contentType).toBe('text/event-stream')
		// A job may finish between the render and the stream's opening, never the other way round
		expect(helloVersion(stream.text)).toBeGreaterThanOrEqual(Number(meta))
	})

	test('a change reaches an open stream as its topics and a version', async ({ page }) => {
		await signIn(page)

		const stream = await readStream(page, 'core.test', true)
		const hello = helloVersion(stream.text)

		const change = /event: change\ndata: (?<data>\{[^\n]*"core\.test"[^\n]*\})\n\n/u.exec(
			stream.text,
		)?.groups?.data

		const said: unknown = JSON.parse(change ?? '{}')
		const version = Number(/"version":(?<version>\d+)/u.exec(change ?? '')?.groups?.version)

		expect(said).toEqual({
			topics: expect.arrayContaining(['core.test']),
			version: expect.any(Number),
		})
		expect(version).toBeGreaterThan(hello)
	})

	test('the events page shows its numbers and publishes with scripts off', async ({ browser }) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()
		await signIn(page)

		await page.goto('/settings/account')
		await page.getByRole('link', { name: 'Events' }).click()
		await expect(page).toHaveURL('/account/events')
		const version = page.locator('[data-version]')
		const before = Number(await version.textContent())

		await page.getByRole('button', { name: 'Publish a test event' }).click()

		await expect(page.getByRole('status')).toContainText('Published core.test as version')
		const said = await page.getByRole('status').textContent()

		const published = Number(
			/Published core\.test as version (?<version>\d+)\./u.exec(said ?? '')?.groups?.version,
		)

		expect(published).toBeGreaterThan(before)
		await expect(version).toHaveText(`${published}`)
		await expect(page.locator('[data-streams]')).toHaveText(/^\d+$/u)
		await context.close()
	})

	test('a change made before the stream opens still reaches the page', async ({ page }) => {
		await signIn(page)

		// The stream is held until the change is made: the page was drawn before it, and its
		// stream opens after it, so no `change` event ever tells the page
		const held = Promise.withResolvers<boolean>()

		await page.route('**/api/v1/events', async (route) => {
			await held.promise
			await route.continue()
		})
		await page.goto('/account/events')
		const version = page.locator('[data-version]')
		const drawn = Number(await version.textContent())

		const said = await page.evaluate(async () => {
			const response = await fetch('/account/events', { method: 'POST' })

			return response.text()
		})

		const published = Number(
			/Published core\.test as version (?<version>\d+)\./u.exec(said)?.groups?.version,
		)

		expect(published).toBeGreaterThan(drawn)
		await expect(version).toHaveText(`${drawn}`)
		held.resolve(true)
		await expect(version).toHaveText(`${published}`)
	})

	test('a fragment is the region alone, never kept', async ({ page }) => {
		await signIn(page)

		const fragment = await page.request.get('/account/events', {
			headers: { 'Oc-Fragment': '1' },
		})

		const whole = await page.request.get('/account/events')
		const html = await fragment.text()

		expect(fragment.status()).toBe(200)
		expect(fragment.headers()['content-type']).toContain('text/html')
		expect(fragment.headers()['cache-control']).toBe('private, no-store')
		expect(fragment.headers().vary).toContain('Oc-Fragment')
		expect(whole.headers().vary).toContain('Oc-Fragment')
		// Astro opens every page with a doctype; a region parses its fragment in a template, where
		// the doctype is dropped
		expect(html.trim()).toMatch(/^(?:<!DOCTYPE html>)?<dl id="events-status"[^]*<\/dl>$/u)
		expect(html).not.toContain('<html')
		expect(html).not.toContain('<nav')
		expect(await whole.text()).toContain('<nav')
	})
})
