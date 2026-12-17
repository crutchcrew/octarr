import { type APIRequestContext, expect, type Page, test } from '@playwright/test'
import * as v from 'valibot'

import { setUp, signIn } from './account'
import { HEALER, SERVICES } from './apps'

/** Collects every Content-Security-Policy violation and console error of `page`. */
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

/** Asks for a pass at once, as an app's webhook does, and waits for the libraries' read to show. */
async function untilRead(page: Page): Promise<void> {
	await page.request.post('/api/v1/healer/webhooks/sonarr', {
		headers: { 'X-Octarr-Webhook-Secret': HEALER.webhookSecret },
		data: { eventType: 'Grab' },
	})
	await expect
		.poll(
			async () => {
				await page.goto('/healer/explain')

				return page.locator('[data-completeness-totals]').count()
			},
			{ timeout: 120_000, intervals: [2000] },
		)
		.toBe(1)
}

/** The problems of a page, but the browser's note on a status the test asked for on purpose. */
function besides(problems: string[], status: number): string[] {
	return problems.filter(
		(problem) =>
			!problem.startsWith(
				`Failed to load resource: the server responded with a status of ${status}`,
			),
	)
}

/** The cause of the incident the mock Sonarr's overdue episode opens. */
const OVERDUE = 'F-S1'

/** An incident's page shows its cause, what octarr would do and, folded away, its evidence. */
async function showsTheIncident(page: Page): Promise<void> {
	await expect(page.locator('[data-incident-title]')).toContainText(OVERDUE)
	await page.locator('[data-incident-record] summary').click()
	await expect(page.locator('[data-incident-explanation]')).toContainText('nothing was done')
	await expect(page.locator('[data-evidence]')).toBeVisible()
	await expect(page.locator('[data-evidence] dt').first()).not.toBeEmpty()
	await expect(page.locator('[data-shadow-proposal]')).toBeVisible()
	await expect(page.locator('[data-shadow-proposal]')).toContainText(/A[0-3]|ESC/u)
	await expect(page.locator('[data-observe-only]')).toBeVisible()
	await expect(page.locator('[data-affected]').first()).toBeVisible()
}

const IncidentRow = v.object({ id: v.number(), key: v.string(), cause: v.string() })

const Incidents = v.object({ total: v.number(), incidents: v.array(IncidentRow) })

/** The incidents `path` lists, asked with the credentials `request` carries. */
async function incidents(
	request: APIRequestContext,
	path: string,
): Promise<v.InferOutput<typeof Incidents>> {
	const answer = await request.get(path)
	const body: unknown = await answer.json()

	return v.parse(Incidents, body)
}

// A server and a database of their own, reading the suite's mock Sonarr, Radarr and qBittorrent
test.describe('healer incidents and explanations', () => {
	test.describe.configure({ mode: 'serial' })

	test('the completeness report counts every show, and a show names each gap', async ({ page }) => {
		// The first pass waits for the engine to settle after it starts
		test.setTimeout(150_000)
		const problems = await watch(page)

		await setUp(page)
		await untilRead(page)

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
		const shows = page.getByRole('region', { name: 'Completeness of every show' })

		await expect(shows.getByRole('rowheader', { name: 'Example Show', exact: true })).toBeVisible()
		await shows.getByRole('link', { name: 'Example Show', exact: true }).click()

		await expect(page).toHaveURL(/\/healer\/explain\?app=sonarr&series=\d+$/u)
		const report = page.locator('[data-show-report]')

		await expect(report).toHaveCount(1)
		await expect(report.locator('[data-verdict]')).toHaveText(/^(?:Complete|Not complete): /u)
		await expect(report.locator('[data-season="1"]')).toBeVisible()
		// The same series explained, gap by gap
		await expect(page.locator('[data-explain-message]')).toContainText(/\d+ items? match/u)
		expect(problems).toEqual([])
	})

	test('a title asked in the form says why each episode is missing', async ({ page }) => {
		const problems = await watch(page)

		await signIn(page)
		await page.goto('/healer/explain')
		await page.getByLabel('Title').fill('Another Example Show')
		await page.getByLabel('Kind').selectOption('episode')
		await page.getByRole('button', { name: 'Explain' }).click()

		await expect(page).toHaveURL(/q=Another\+Example\+Show/u)
		const items = page.getByRole('list', { name: 'Items explained' })

		await expect(items.getByRole('listitem').first()).toBeVisible()
		await expect(items.locator('[data-why]').first()).not.toBeEmpty()
		await expect(page.locator('[data-show-report]')).toHaveCount(1)

		// A question that names nothing is the reader's to fix, and the page says so
		const refused = await page.goto('/healer/explain?season=1')

		expect(refused?.status()).toBe(400)
		await expect(page.locator('[data-explain-failed]')).toContainText('need a `series`')
		expect(besides(problems, 400)).toEqual([])
	})

	test('the incidents list filters with the form, and an incident shows what octarr would do', async ({
		page,
	}) => {
		const problems = await watch(page)

		await signIn(page)
		await page
			.getByRole('navigation', { name: 'Main' })
			.getByRole('link', { name: 'Healer' })
			.click()
		await page
			.getByRole('navigation', { name: 'Healer' })
			.getByRole('link', { name: 'Incidents' })
			.click()

		await expect(page).toHaveURL('/healer/incidents')
		await expect(page.locator('[data-incident-filters]')).toBeVisible()

		const listed = await incidents(page.request, '/api/v1/healer/incidents?status=all')
		// The mock Sonarr's overdue episode is the first pass's incident
		const overdue = listed.incidents.find((one) => one.cause === OVERDUE)

		expect(overdue, JSON.stringify(listed)).toBeDefined()
		await page.getByLabel('Cause').selectOption(OVERDUE)
		await page.getByLabel('State', { exact: true }).selectOption('all')
		await page.getByRole('button', { name: 'Show' }).click()
		await expect(page).toHaveURL(new RegExp(`status=all&cause=${OVERDUE}`, 'u'))
		await expect(page.locator('[data-incident]').first()).toHaveAttribute('data-cause', OVERDUE)
		await page.locator('[data-incident]').first().getByRole('link').click()

		await expect(page).toHaveURL(/\/healer\/incidents\/[^/]+$/u)
		await showsTheIncident(page)

		const missing = await page.goto('/healer/incidents/no-such-incident')

		expect(missing?.status()).toBe(404)
		await expect(page.locator('[data-incident-failed]')).toContainText('No incident has that key')
		expect(besides(problems, 404)).toEqual([])
	})

	test('an agent with a read token gets every answer, and no key of any app', async ({
		page,
		playwright,
	}) => {
		await signIn(page)
		await page.goto('/account/tokens')
		await page.getByLabel('Name').fill('agent')
		await page.getByRole('checkbox', { name: 'act:a1' }).uncheck()
		await page.getByRole('button', { name: 'Create token' }).click()
		// With `read` alone
		const token = await page.getByLabel('New token').inputValue()

		// No cookie: the token alone, as a script sends it
		const agent = await playwright.request.newContext({
			baseURL: test.info().project.use.baseURL,
			extraHTTPHeaders: { Authorization: `Bearer ${token}` },
		})

		const listed = await incidents(agent, '/api/v1/healer/incidents')

		const paths = [
			'/api/v1/healer/incidents?status=all',
			...listed.incidents.map(({ id }) => `/api/v1/healer/incidents/${id}`),
			'/api/v1/healer/explain?q=Example',
			'/api/v1/healer/explain?type=movie&q=Example',
			'/api/v1/healer/completeness',
			'/api/v1/healer/completeness?q=Example&incomplete=1',
		]

		const answers = await Promise.all(
			paths.map(async (path) => {
				const answer = await agent.get(path)

				return { path, status: answer.status(), body: await answer.text() }
			}),
		)

		for (const { path, status, body } of answers) {
			expect(status, path).toBe(200)

			for (const key of Object.values(SERVICES.keys)) {
				expect(body, path).not.toContain(key)
			}
		}

		// Reading is all it may do
		const write = await agent.post('/api/v1/healer/webhooks/sonarr', { data: {} })

		expect(write.status()).not.toBe(202)
		await agent.dispose()
	})

	test('a key typed into the address of a page is never shown back', async ({ page }) => {
		const key = SERVICES.keys.SONARR_API_KEY
		const typed = encodeURIComponent(key)

		await signIn(page)

		for (const path of [
			`/healer/explain?q=${typed}`,
			`/healer/explain?q=${typed}&type=episode&incomplete=1`,
			`/healer/incidents?app=${typed}&status=all`,
			`/healer/incidents/${typed}`,
			`/healer/explain?after=${typed}%3A1`,
			`/healer/explain?q=Example&after=${typed}`,
		]) {
			// oxlint-disable-next-line no-await-in-loop -- One page at a time, in one tab
			await page.goto(path)
			// oxlint-disable-next-line no-await-in-loop -- The page as it was served
			const html = await page.content()

			expect(html, path).not.toContain(key)
		}

		// The question is shown as the engine took it, the key scrubbed out of it
		await page.goto(`/healer/explain?q=${typed}`)
		await expect(page.getByLabel('Title')).toHaveValue('[redacted]')
	})

	test('every page of incidents and explanations is whole with scripts off', async ({
		browser,
	}) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await signIn(page)

		await page.goto('/healer/incidents?status=all')
		await expect(page.locator('[data-healer-incidents]')).toBeVisible()
		await page.locator(`[data-incident][data-cause="${OVERDUE}"]`).first().getByRole('link').click()
		await expect(page).toHaveURL(/\/healer\/incidents\/[^/]+$/u)
		await showsTheIncident(page)

		await page.goto('/healer/explain?q=Example+Show')
		await expect(page.locator('[data-why]').first()).not.toBeEmpty()
		await expect(page.locator('[data-show-report]').first()).toBeVisible()

		await page.goto('/healer/explain')
		await page.getByLabel('Title').fill('Example Movie')
		await page.getByLabel('Kind').selectOption('movie')
		await page.getByRole('button', { name: 'Explain' }).click()
		await expect(page.locator('[data-item-state]').first()).toBeVisible()
		// A movie has no show to report on
		await expect(page.locator('[data-healer-completeness]')).toHaveCount(0)

		await context.close()
	})
})
