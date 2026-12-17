import { expect, type Page, test } from '@playwright/test'

import { setUp, signIn } from './account'
import { HEALER } from './apps'

/**
 * Collects every Content-Security-Policy violation and console error of `page` from its first
 * document on. The page reports a violation in its console too: the listener is added before any
 * of its own code, and the policy doesn't apply to it.
 */
async function watch(page: Page): Promise<string[]> {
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

/** The healer's first pass runs a while after the engine starts; this waits for one to show. */
async function untilPassed(page: Page): Promise<void> {
	await expect
		.poll(
			async () => {
				await page.goto('/healer/')

				return page.locator('[data-last-pass]').count()
			},
			{ timeout: 120_000, intervals: [2000] },
		)
		.toBe(1)
}

/** The number a count of the overview shows. */
async function shown(page: Page, selector: string): Promise<number> {
	return Number(await page.locator(selector).first().textContent())
}

// A server and a database of their own, reading Sonarr, Radarr and qBittorrent: the suite's mocks,
// serving their small invented libraries
test.describe('healer', () => {
	test.describe.configure({ mode: 'serial' })

	test('the overview says what the last pass found, in the policy', async ({ page }) => {
		// The first pass waits for the engine to settle after it starts
		test.setTimeout(150_000)
		const problems = await watch(page)

		await setUp(page)
		await untilPassed(page)

		await expect(page.getByRole('navigation', { name: 'Healer' }).getByRole('link')).toHaveText([
			'Overview',
			'Incidents',
			'Library',
			'Queue',
			'Why missing?',
			'Requests',
			'Merges',
			'Space',
			'Aliases',
			'Settings',
		])
		expect(await shown(page, '[data-count="missing"] dd')).toBeGreaterThan(0)
		await Promise.all(
			['sonarr', 'radarr', 'qbittorrent'].map(async (name) =>
				expect(page.locator(`[data-app-read="${name}"]`)).toContainText('Answers'),
			),
		)
		await expect(page.locator('[data-last-pass]')).toContainText('none of them a write')
		await expect(page.locator('[data-status="healer"]')).toContainText('sonarr')
		// The server writes the time before any script could
		await expect(page.locator('[data-last-pass] time').first()).toHaveAttribute('datetime', /Z$/u)

		await page.goto('/')
		await expect(page.locator('[data-service="healer"]')).toContainText(
			/Watching \d+ series and \d+ movies\./u,
		)
		expect(problems).toEqual([])
	})

	test('the library shows each season of each series, and the movies', async ({ page }) => {
		const problems = await watch(page)

		await signIn(page)
		await page
			.getByRole('navigation', { name: 'Main' })
			.getByRole('link', { name: 'Healer' })
			.click()
		await page
			.getByRole('navigation', { name: 'Healer' })
			.getByRole('link', { name: 'Library' })
			.click()

		await expect(page).toHaveURL('/healer/library')
		await expect(page.locator('[data-library-totals]')).toBeVisible()
		const series = page.getByRole('region', { name: 'Series and their seasons' })

		await expect(series.getByRole('rowheader', { name: 'Example Show', exact: true })).toBeVisible()
		const gap = series.locator('[data-season-status="missing"]').first()

		await expect(gap).toContainText(/\d+ missing/u)
		// A season leads to its episodes, each with why it has no file
		await gap.getByRole('link').click()
		await expect(page).toHaveURL(/\/healer\/explain\?app=[^&]+&series=\d+&season=\d+$/u)
		await expect(page.locator('[data-item-state]').first()).toBeVisible()
		await page.goBack()
		await expect(page.getByRole('region', { name: 'Movies in the library' })).toBeVisible()
		expect(problems).toEqual([])
	})

	test('the queue joins each row to its download or says why it cannot', async ({ page }) => {
		const problems = await watch(page)

		await signIn(page)
		await page.goto('/healer/queue')

		const rows = page.getByRole('region', { name: 'Queue rows' })

		await expect(rows).toBeVisible()
		await expect(rows.locator('[data-link="joined"]').first()).toContainText('Joined')
		// A row Sonarr could not match to its library is kept, and said to be so
		await expect(rows.getByText('Not in the library').first()).toBeVisible()
		expect(problems).toEqual([])
	})

	test('a webhook asks for a pass, and the open overview shows it with no reload', async ({
		page,
		playwright,
	}) => {
		await signIn(page)

		await page.goto('/healer/')
		await expect(page.locator('[data-last-pass]')).toBeVisible()

		const navigations: string[] = []

		page.on('framenavigated', (frame) => {
			if (frame === page.mainFrame()) {
				navigations.push(frame.url())
			}
		})
		await page.evaluate(() => {
			document.documentElement.dataset.kept = 'yes'
		})
		const before = await shown(page, '[data-passes]')

		// The apps call it with the secret and nothing else: no session and no token
		const refused = await page.request.post('/api/v1/healer/webhooks/sonarr', {
			headers: { 'X-Octarr-Webhook-Secret': 'not-it' },
			data: { eventType: 'Grab' },
		})

		expect(refused.status()).toBe(401)

		const taken = await playwright.request.newContext({ baseURL: test.info().project.use.baseURL })

		const answer = await taken.post('/api/v1/healer/webhooks/sonarr', {
			headers: { 'X-Octarr-Webhook-Secret': HEALER.webhookSecret },
			data: { eventType: 'Grab' },
		})

		expect(answer.status()).toBe(202)
		expect(await answer.json()).toEqual({ refresh: true })
		await taken.dispose()

		await expect
			.poll(async () => shown(page, '[data-passes]'), { timeout: 30_000 })
			.toBeGreaterThan(before)
		await expect(page.locator('html')).toHaveAttribute('data-kept', 'yes')
		expect(navigations).toEqual([])
	})

	test('a live page asks for itself again with its query, and escapes what the apps named', async ({
		page,
	}) => {
		const problems = await watch(page)

		await signIn(page)
		await page.goto('/healer/queue?app=sonarr&kept=%3Cyes%3E')

		// A release title is whatever an indexer called it; the page shows it as text
		const row = page.getByRole('region', { name: 'Queue rows' })

		await expect(row.getByText('Unknown <i>Example</i> Release & Co')).toBeVisible()
		await expect(row.locator('i')).toHaveCount(0)

		const asked = page.waitForRequest(
			(request) =>
				request.headers()['oc-fragment'] === '1' &&
				new URL(request.url()).pathname === '/healer/queue',
		)

		await page.request.post('/api/v1/healer/webhooks/sonarr', {
			headers: { 'X-Octarr-Webhook-Secret': HEALER.webhookSecret },
			data: { eventType: 'Grab' },
		})

		const fetched = await asked
		const url = new URL(fetched.url())

		expect(url.searchParams.get('app')).toBe('sonarr')
		expect(url.searchParams.get('kept')).toBe('<yes>')
		await expect(row.getByText('Unknown <i>Example</i> Release & Co')).toBeVisible()
		await expect(row.locator('i')).toHaveCount(0)
		expect(problems).toEqual([])
	})

	test('every page of the healer is whole with scripts off', async ({ browser }) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await signIn(page)

		await page.goto('/healer/')
		await expect(page.locator('[data-last-pass]')).toBeVisible()
		await expect(page.locator('[data-count="missing"]')).toBeVisible()

		await page.goto('/healer/library')
		await expect(page.locator('[data-season-status]').first()).toBeVisible()

		await page.goto('/healer/queue')
		await expect(page.locator('[data-link]').first()).toBeVisible()

		await context.close()
	})
})
