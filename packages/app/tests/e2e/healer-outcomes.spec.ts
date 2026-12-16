import { expect, type Page, test } from '@playwright/test'

import { setUp, signIn } from './account'
import { OUTCOMES_FIXTURE as FIXTURE } from './outcome-library'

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

/** The outcome pass follows the healer's first pass, a while after the engine starts. */
async function untilShown(page: Page, path: string, selector: string): Promise<void> {
	await expect
		.poll(
			async () => {
				await page.goto(path)

				return page.locator(selector).count()
			},
			{ timeout: 150_000, intervals: [2000] },
		)
		.toBeGreaterThan(0)
}

// A server and a database of their own, reading a Sonarr, a qBittorrent and a request app that
// serve an invented library, with the qBittorrent's files on disk
test.describe('healer outcomes', () => {
	test.describe.configure({ mode: 'serial' })

	test('the requests page follows a request to the stage it reached', async ({ page }) => {
		// The first pass waits for the engine to settle after it starts
		test.setTimeout(180_000)
		const problems = await problemsOf(page)

		await setUp(page)
		await untilShown(page, '/healer/timeline', `[data-request="${FIXTURE.request}"]`)

		await expect(
			page.getByRole('navigation', { name: 'Healer' }).getByRole('link', { name: 'Requests' }),
		).toHaveAttribute('aria-current', 'page')
		const row = page.locator(`[data-request="${FIXTURE.request}"]`)

		await expect(row.getByRole('rowheader')).toContainText(FIXTURE.survivor)
		await expect(row.locator('[data-current-stage]')).toBeVisible()
		// Requested when the request app says, and approved since
		await expect(row.locator('[data-step="requested"][data-reached]')).toBeVisible()
		await expect(row.locator('[data-step="approved"][data-reached]')).toBeVisible()
		await expect(row.locator('[data-step="requested"] time')).toHaveAttribute(
			'datetime',
			'2024-01-05T10:00:00.000Z',
		)
		await expect(row.locator('[data-next-step]')).not.toBeEmpty()
		expect(problems).toEqual([])
	})

	test('the merges page shows the prepared merge, which deletes no files', async ({ page }) => {
		const problems = await problemsOf(page)

		await signIn(page)
		await untilShown(page, '/healer/merges', '[data-merge]')

		const merge = page.locator('[data-merge]')

		await expect(merge).toHaveCount(1)
		await expect(merge.locator('[data-merge-title]')).toHaveText(
			`${FIXTURE.survivor} ← ${FIXTURE.source}`,
		)
		await expect(merge).toHaveAttribute('data-merge-status', 'prepared')
		await expect(merge.locator('[data-merge-deletes="no"]')).toHaveText('Deletes no files')
		await expect(merge.locator('[data-merge-fills]')).toHaveText('Fills 2 missing episodes')
		await expect(merge.locator('[data-merge-completes]')).toHaveText(
			`Completes ${FIXTURE.survivor}`,
		)
		await expect(merge.locator('[data-merge-steps] li').first()).toBeVisible()
		expect(problems).toEqual([])
	})

	test('the space page names the single episode the pack replaced', async ({ page }) => {
		const problems = await problemsOf(page)

		await signIn(page)
		await untilShown(page, '/healer/space', '[data-candidate]')

		const candidate = page.locator(`[data-candidate="${FIXTURE.singleHash}"]`)

		await expect(page.locator('[data-candidate]')).toHaveCount(1)
		await expect(candidate).toHaveAttribute('data-reason', 'superseded')
		await expect(candidate).toContainText(FIXTURE.single)
		await expect(candidate).toContainText('Superseded')
		await expect(candidate.locator('[data-pack]')).toHaveText(`By the pack ${FIXTURE.pack}`)
		await expect(candidate).toContainText('8.2 kB')
		// The pack feeds the library: it is never a candidate
		await expect(page.locator(`[data-candidate="${FIXTURE.packHash}"]`)).toHaveCount(0)
		expect(problems).toEqual([])
	})

	test('the downloads list shows the verdict on that transfer and nothing on the pack', async ({
		page,
	}) => {
		// The client is asked at most once a minute, and the transfer's page waits its turn
		test.setTimeout(120_000)
		const problems = await problemsOf(page)

		await signIn(page)
		await page.goto('/downloads')

		const single = page.locator(`tr[data-transfer="qbittorrent/${FIXTURE.singleHash}"]`)

		const pack = page.locator(`tr[data-transfer="qbittorrent/${FIXTURE.packHash}"]`)

		await expect(single.locator('[data-verdict="superseded"]')).toContainText('Superseded')
		await expect(single.locator('[data-verdict="superseded"]')).toContainText(
			`Replaced by pack ${FIXTURE.pack}.`,
		)
		await expect(pack).toBeVisible()
		await expect(pack.locator('[data-verdict]')).toHaveCount(0)

		expect(problems).toEqual([])

		// The transfer's own page says the same. While the client may not be asked again yet the
		// page answers 503 and fills in by itself, so its console is not checked
		await single.getByRole('link', { name: FIXTURE.single }).click()
		await expect(page.locator('[data-verdicts] [data-verdict="superseded"]')).toContainText(
			'Superseded',
			{ timeout: 90_000 },
		)
	})
})
