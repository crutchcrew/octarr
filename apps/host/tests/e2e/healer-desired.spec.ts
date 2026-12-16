import { expect, type Page, test } from '@playwright/test'
import * as v from 'valibot'

import { setUp, signIn } from './account'
import { SERVICES } from './apps'
import { DESIRED } from './changed-apps'

/** The Sonarr mock this spec changes behind octarr's back, and the key it takes. */
const sonarr = {
	url: `http://127.0.0.1:${DESIRED.ports.sonarr}`,
	headers: { 'X-Api-Key': SERVICES.keys.SONARR_API_KEY },
}

/** The first check of the apps runs a while after the engine starts; this waits for it. */
async function untilChecked(page: Page): Promise<void> {
	await expect
		.poll(
			async () => {
				await page.goto('/healer/settings')

				return page.locator('[data-contracts]').count()
			},
			{ timeout: 120_000, intervals: [2000] },
		)
		.toBe(1)
}

/** The mock's indexers, each kept whole so a change can send it back with one field changed. */
const Indexers = v.array(v.looseObject({ id: v.number(), priority: v.number() }))

/** Every indexer of the mock, as Sonarr's API lists them. */
async function indexersOf(page: Page): Promise<v.InferOutput<typeof Indexers>> {
	const read = await page.request.get(`${sonarr.url}/api/v3/indexer`, { headers: sonarr.headers })
	const body: unknown = await read.json()

	return v.parse(Indexers, body)
}

/**
 * Changes the mock's first indexer, as someone would in Sonarr itself. Each call writes a priority
 * no earlier check saw, so whichever check runs next finds a change.
 */
async function changeIndexer(page: Page, priority: number): Promise<void> {
	const indexers = await indexersOf(page)
	const first = indexers.find((indexer) => indexer.id === 1)

	expect(first).toBeDefined()

	const written = await page.request.put(`${sonarr.url}/api/v3/indexer/1`, {
		headers: sonarr.headers,
		data: { ...first, priority },
	})

	expect(written.ok()).toBe(true)
}

// A server and a database of their own, reading mocks no other spec changes, with a desired
// state that only reports
test.describe('healer desired state', () => {
	test.describe.configure({ mode: 'serial' })

	test('settings show the loaded document by its hash, and only read it', async ({ page }) => {
		test.setTimeout(150_000)

		await setUp(page)
		await untilChecked(page)

		const hash = page.locator('[data-hash]')
		const full = await hash.getAttribute('data-hash')

		expect(full).toMatch(/^[0-9a-f]{64}$/u)
		const short = await hash.textContent()

		expect(full?.startsWith(short?.trim() ?? '-')).toBe(true)
		await expect(page.locator('[data-assertions]')).toContainText('recycle_bin_cleanup_days')
		// The document is a file on the server: nothing on the page edits it
		await expect(page.locator('[data-desired] textarea, [data-desired] input')).toHaveCount(0)

		// The same document hashes the same on every load
		await page.reload()
		await expect(page.locator('[data-hash]')).toHaveAttribute('data-hash', full ?? '')
	})

	test('an alias is added and removed', async ({ page }) => {
		await signIn(page)
		await page.goto('/healer/aliases')
		await expect(page.getByText('No aliases yet')).toBeVisible()

		await page.getByLabel('Series id').fill('1')
		await page.getByLabel('Other title').fill('A Made Up Other Title')
		await page.getByRole('button', { name: 'Add' }).click()

		await expect(page.getByText('The alias was added.')).toBeVisible()
		const row = page.locator('[data-alias="A Made Up Other Title"]')
		await expect(row).toContainText('Owner')

		// The same alias twice is one alias
		await page.getByLabel('Series id').fill('1')
		await page.getByLabel('Other title').fill('A Made Up Other Title')
		await page.getByRole('button', { name: 'Add' }).click()
		await expect(page.getByRole('alert')).toBeVisible()

		await page.goto('/healer/aliases')
		await row.getByRole('button', { name: 'Remove' }).click()
		await expect(page.getByText('The alias was removed.')).toBeVisible()
		await expect(row).toHaveCount(0)
	})

	test('a change made outside octarr shows masked, and its restore is asked for first', async ({
		page,
	}) => {
		test.setTimeout(240_000)
		await signIn(page)

		let priority = 30

		await expect
			.poll(
				async () => {
					priority += 1
					await changeIndexer(page, priority)
					await page.goto('/apps/changes')
					await page.getByRole('button', { name: 'Check now' }).click()
					await page.waitForTimeout(5000)
					await page.goto('/apps/changes')

					return page.locator('[data-change]').count()
				},
				{ timeout: 200_000, intervals: [1000] },
			)
			.toBeGreaterThan(0)

		const change = page.locator('[data-change]').first()

		await expect(change).toContainText('Indexer 1')
		await expect(change.locator('[data-diff]')).toContainText('priority')
		// The indexer's key is in the app; octarr keeps and shows only that it is masked
		await expect(page.locator('body')).not.toContainText('example-indexer-key-')

		await expect(change.locator('[data-restore-preview]')).toBeVisible()
		await change.getByRole('button', { name: 'Put back' }).click()

		const dialog = page.getByRole('alertdialog')

		await expect(dialog).toContainText('Put back')
		await dialog.getByRole('button', { name: 'Put back' }).click()

		// Every playbook starts by only observing, so the restore is written down and nothing sent
		await expect(page).toHaveURL(/done=observed/u)
		await expect(page.locator('[data-change]').first().locator('[data-restore-status]')).toHaveText(
			'Observed only',
		)

		const indexers = await indexersOf(page)

		expect(indexers.find((indexer) => indexer.id === 1)?.priority).toBe(priority)
	})
})
