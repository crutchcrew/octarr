import { spawn } from 'bun'
import { join } from 'node:path'

import { expect, type Locator, type Page, test } from '@playwright/test'

import { setUp, signIn } from './account'
import { DOWNLOADS } from './apps'

/** Every policy violation and console error of `page`, from its first document on. */
async function problemsOf(page: Page): Promise<string[]> {
	const problems: string[] = []

	await page.addInitScript(() => {
		document.addEventListener('securitypolicyviolation', (event) => {
			// oxlint-disable-next-line no-console -- The console is where the test hears of it
			console.error(`policy: ${event.violatedDirective} blocked ${event.blockedURI}`)
		})
	})
	page.on('console', (message) => {
		if (message.type() === 'error') {
			problems.push(message.text())
		}
	})
	page.on('pageerror', (error) => {
		problems.push(`page: ${error.message}`)
	})

	return problems
}

/** The rows of the list that belong to `client`. */
function rows(page: Page, client: string): Locator {
	return page.locator(`tr[data-transfer^="${client}/"]`)
}

// A server and a database of their own, reading three download clients from the config
// directory the suite wrote: a mock qBittorrent, a mock Transmission, and a second Transmission
// whose port nothing listens on until the last test starts it
test.describe('downloads', () => {
	test.describe.configure({ mode: 'serial' })

	test('the first account sees Downloads in the navigation', async ({ page }) => {
		await setUp(page)

		const nav = page.getByRole('navigation', { name: 'Main' })

		await expect(nav.getByRole('link', { name: 'Downloads' })).toBeVisible()
		// Healer is off here and no Downloads page has opened yet, so every download client stays idle
		await expect(page.locator('[data-service="downloads"]')).toContainText('Not asked yet')
		await expect(page.locator('[data-apps-idle]')).toContainText('torrents')
		await expect(page.locator('[data-apps-idle]')).toContainText('daemon')

		await page.goto('/apps')
		await expect(page.locator('[data-app="torrents"]')).toContainText(
			'Asked only while its page is open',
		)
	})

	test('one list holds the transfers of both clients, and the one that is down says so', async ({
		page,
	}) => {
		// What a client can do is read once its first minute's requests leave room
		test.setTimeout(150_000)

		await signIn(page)
		await page.goto('/downloads')

		await expect(page.locator('[data-total]')).toHaveText('34')
		await expect(rows(page, 'torrents')).toHaveCount(18)
		await expect(rows(page, 'daemon')).toHaveCount(16)
		await expect(page.locator('[data-client="torrents"]')).toHaveAttribute('data-health', 'ok')
		await expect(page.locator('[data-client="daemon"]')).toHaveAttribute('data-health', 'ok')
		await expect(page.locator('[data-client="spare"]')).toHaveAttribute(
			'data-health',
			'unreachable',
		)
		await expect(page.locator('[data-degraded="spare"]')).toContainText('spare')
		await expect(page.locator('[data-client="torrents"]')).toContainText('v5.2.4')
		// Transmission says what it can do in one request, read once the first reads leave room;
		// qBittorrent would take more requests than it may be sent in a minute, so it is not asked
		await expect(page.locator('[data-client="daemon"] [data-capabilities]')).toContainText(
			'Categories',
			{ timeout: 120_000 },
		)
		await expect(page.locator('[data-client="torrents"] [data-capabilities]')).toHaveCount(0)

		await page.locator('[data-filter="seeding"]').click()

		await expect(page).toHaveURL(/state=seeding/u)

		const states = await page
			.locator('tr[data-transfer]')
			.evaluateAll((found) => found.map((row) => row.dataset.state))

		expect(states.length).toBeGreaterThan(0)
		expect(new Set(states)).toEqual(new Set(['seeding']))

		await page.goto('/downloads')
		await page.getByLabel('Search').fill('Torrent 12')
		await page.getByRole('button', { name: 'Show' }).click()

		await expect(page).toHaveURL(/q=Torrent\+12/u)
		await expect(page.locator('tr[data-transfer]')).toHaveCount(2)
	})

	test('a transfer’s page shows its files, trackers and client', async ({ page }) => {
		await signIn(page)
		await page.goto('/downloads?client=daemon&per=1')

		await rows(page, 'daemon').first().getByRole('link').click()

		await expect(page).toHaveURL(/\/downloads\/daemon\/[0-9a-f]+$/u)
		await expect(page.locator('[data-transfer-name]')).toContainText('Example Torrent')
		await expect(page.locator('[data-facts]')).toContainText('daemon')
		await expect(page.getByRole('heading', { name: /Files/u })).toBeVisible()
		await expect(page.getByRole('heading', { name: 'Trackers' })).toBeVisible()
		await expect(page.locator('[data-transfer-detail] [data-client="daemon"]')).toBeVisible()

		const missing = await page.goto('/downloads/daemon/0000000000000000000000000000000000000000')

		expect(missing?.status()).toBe(404)
		await expect(page.locator('[data-transfer-gone]')).toContainText('This transfer is gone')
	})

	test('a transfer that goes ends the open page’s fragment cleanly, and a bad id is not found', async ({
		page,
	}) => {
		await signIn(page)

		// The open page asks for its fragment again when the transfer's topic fires; once the
		// transfer is gone that answer still draws, in place of the details
		const fragment = await page.request.get(
			'/downloads/daemon/0000000000000000000000000000000000000000',
			{ headers: { 'Oc-Fragment': '1' } },
		)

		expect(fragment.status()).toBe(200)
		expect(await fragment.text()).toContain('data-transfer-gone')

		// Each segment is decoded once: an id holding an escaped hash reaches the client as it is,
		// and no client has it. The front door turns away a page path with an escaped slash or
		// `%`, or with escapes that spell no UTF-8, before the web process reads it at all.
		const statuses = await Promise.all(
			['a%23b%3Fc', 'abc%2Fdef', '100%25', '%E0%A4%A'].map(async (id) => {
				const response = await page.request.get(`/downloads/torrents/${id}`)

				return response.status()
			}),
		)

		expect(statuses).toEqual([404, 400, 400, 400])
	})

	test('the pages run under the strict policy and watch through the event stream', async ({
		page,
	}) => {
		const problems = await problemsOf(page)

		await signIn(page)

		const watching = page.waitForRequest((request) =>
			request.url().endsWith('/api/v1/events?watch=downloads'),
		)

		const response = await page.goto('/downloads')

		await watching

		const policy = response?.headers()['content-security-policy'] ?? ''

		expect(policy).toMatch(/script-src[^;]*'nonce-/u)
		expect(policy).not.toContain("'unsafe-inline'")

		await page.locator('tr[data-transfer^="daemon/"] a').first().click()
		await expect(page.locator('[data-transfer-detail]')).toBeVisible()

		expect(problems).toEqual([])
	})

	test('the list, its filters, its pages and a transfer read with scripts off', async ({
		browser,
	}) => {
		// A client is asked at most six times a minute, and the test before this one used them
		test.setTimeout(120_000)

		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await signIn(page)
		await page.goto('/downloads')

		await expect(page.locator('[data-total]')).toHaveText('34')
		await expect(page.locator('tr[data-transfer]')).toHaveCount(34)
		await expect(page.locator('[data-degraded="spare"]')).toBeVisible()

		await page.getByLabel('State', { exact: true }).selectOption('error')
		await page.getByRole('button', { name: 'Show' }).click()

		await expect(page).toHaveURL(/state=error/u)

		const states = await page
			.locator('tr[data-transfer]')
			.evaluateAll((found) => found.map((row) => row.dataset.state))

		expect(new Set(states)).toEqual(new Set(['error']))

		await page.goto('/downloads?per=10')
		await page.getByRole('navigation', { name: 'Pages of transfers' }).getByText('2').click()

		await expect(page).toHaveURL(/page=2/u)
		await expect(page.locator('tr[data-transfer]')).toHaveCount(10)

		await page.locator('tr[data-transfer] a').first().click()

		await expect(page.locator('[data-transfer-detail]')).toBeVisible()
		// The lists just drawn may have spent what the client may be asked this minute; then the
		// page says so and the browser asks for it again until it may
		await expect(page.locator('[data-facts] time').first()).toHaveAttribute('datetime', /Z$/u, {
			timeout: 75_000,
		})

		await context.close()
	})

	test('an open page draws a client that comes back, with no reload', async ({ page }) => {
		// The client that comes back is asked again once its breaker lets it: the breaker of a
		// client that was down through the tests before this one stays open for minutes, doubling
		// up to five. Its transfer's page then waits for its budget.
		test.setTimeout(480_000)

		await signIn(page)
		await page.goto('/downloads')

		await expect(page.locator('[data-degraded="spare"]')).toBeVisible()
		await expect(page.locator('[data-total]')).toHaveText('34')

		// A mark the page would lose if it loaded again
		await page.evaluate(() => {
			document.body.dataset.marked = 'yes'
		})

		const spare = spawn([DOWNLOADS.mockBinary, join(DOWNLOADS.dir, 'spare.json')], {
			stdout: 'ignore',
			stderr: 'ignore',
		})

		try {
			// The page watches, so the engine asks the clients every few seconds and tells the
			// page when what they say changes. A client that failed is asked again once its
			// breaker lets it.
			await expect(page.locator('[data-degraded="spare"]')).toHaveCount(0, { timeout: 330_000 })
			await expect(page.locator('[data-total]')).toHaveText('35')
			await expect(page.locator('[data-client="spare"]')).toHaveAttribute('data-health', 'ok')
			await expect(rows(page, 'spare')).toHaveCount(1)
			await expect(page.locator('body')).toHaveAttribute('data-marked', 'yes')

			// Its private tracker's key reaches neither the page nor the API
			const { hash, key } = DOWNLOADS.tracker

			await rows(page, 'spare').getByRole('link').click()
			// The page may first say it is waiting for the client's budget, and fills in once
			// the engine may ask
			await expect(page.locator('[data-transfer-detail]')).toContainText('tracker.example:8443', {
				timeout: 90_000,
			})
			expect(await page.content()).not.toContain(key)

			const answer = await page.request.get(`/api/v1/downloads/transfers/spare/${hash}`)

			expect(answer.status()).toBe(200)

			const body = await answer.text()

			expect(body).toContain('tracker.example:8443')
			expect(body).not.toContain(key)
		} finally {
			spare.kill()
			await spare.exited
		}
	})
})
