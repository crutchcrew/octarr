import { expect, type Page, test } from '@playwright/test'
import * as v from 'valibot'

import { setUp, signIn } from './account'

const LedgerRow = v.object({
	service: v.string(),
	playbook: v.string(),
	status: v.string(),
	target: v.object({ kind: v.string(), id: v.string() }),
})

const Ledger = v.object({ actions: v.array(LedgerRow) })

/**
 * Opens the page of the first transfer of `client` in `state`, once the engine has read it and
 * the page shows what may be done to it. Returns the transfer's id.
 */
async function openTransfer(page: Page, client: string, state: string): Promise<string> {
	const row = page.locator(`tr[data-transfer^="${client}/"][data-state="${state}"]`).first()

	await expect
		.poll(
			async () => {
				await page.goto(`/downloads?client=${client}`)

				return row.count()
			},
			{ timeout: 90_000, intervals: [2000] },
		)
		.toBeGreaterThan(0)

	const key = (await row.getAttribute('data-transfer')) ?? ''
	const id = key.slice(client.length + 1)

	await expect
		.poll(
			async () => {
				await page.goto(`/downloads/${client}/${id}`)

				return page.locator('[data-transfer-actions]').count()
			},
			{ timeout: 90_000, intervals: [2000] },
		)
		.toBe(1)

	return id
}

/** The rows of the ledger written for the downloads service. */
async function ledger(page: Page): Promise<v.InferOutput<typeof LedgerRow>[]> {
	const answer = await page.request.fetch('/api/v1/core/actions?service=downloads')

	expect(answer.ok()).toBe(true)

	return v.parse(Ledger, await answer.json()).actions
}

// A server and a database of their own, with a mock qBittorrent and a mock Transmission no other
// spec reads: what these tests pause, move and remove stays gone in every later test here
test.describe('downloads actions', () => {
	test.describe.configure({ mode: 'serial' })

	test('the owner sets up and lets octarr act', async ({ page }) => {
		await setUp(page)

		// A fresh install only observes; the owner turns acting on from the ledger
		await page.goto('/ledger')
		await page.getByRole('button', { name: 'Auto', exact: true }).click()
		await expect(page.locator('[data-mode]')).toHaveText('Auto')
	})

	test('a transfer is paused from its page, and the ledger says the downloads service did it', async ({
		page,
	}) => {
		test.setTimeout(180_000)

		await signIn(page)

		const id = await openTransfer(page, 'daemon', 'seeding')

		await page.locator('[data-action="pause"]').click()

		await expect(page).toHaveURL(new RegExp(`/downloads/daemon/${id}\\?done=succeeded$`, 'u'))
		await expect(page.locator('[data-action-done]')).toBeVisible()

		const rows = await ledger(page)
		const paused = rows.find((row) => row.playbook === 'pause' && row.target.id === id)

		expect(paused?.service).toBe('downloads')
		expect(paused?.status).toBe('succeeded')
		expect(paused?.target.kind).toBe('download')
	})

	test('a transfer moves in the queue only where its client can move one', async ({ page }) => {
		// What a client can do is read once its first minute's requests leave room
		test.setTimeout(240_000)

		await signIn(page)

		const id = await openTransfer(page, 'daemon', 'seeding')

		await expect
			.poll(
				async () => {
					await page.goto(`/downloads/daemon/${id}`)

					return page.locator('[data-reorder]').count()
				},
				{ timeout: 150_000, intervals: [5000] },
			)
			.toBe(1)

		await page.locator('[data-move="bottom"]').click()

		await expect(page).toHaveURL(/\?done=(?:succeeded|already_done)$/u)

		const rows = await ledger(page)

		expect(rows.some((row) => row.playbook === 'reorder' && row.target.id === id)).toBe(true)

		// QBittorrent's capabilities are never read, so its transfers offer no move at all
		await openTransfer(page, 'torrents', 'seeding')
		await expect(page.locator('[data-reorder]')).toHaveCount(0)
	})

	test('removing a transfer with its data is confirmed in a dialog first', async ({ page }) => {
		test.setTimeout(180_000)

		await signIn(page)

		const id = await openTransfer(page, 'torrents', 'seeding')

		await page.locator('[data-action="remove-with-data"]').click()

		const dialog = page.getByRole('alertdialog')

		await expect(dialog).toContainText('no recycle bin')
		await dialog.getByRole('button', { name: 'Remove and delete' }).click()

		// The list says what became of it, and no longer holds it
		await expect(page).toHaveURL(/\/downloads\?removed=delete$/u)
		await expect(page.locator('[data-removed="delete"]')).toBeVisible()
		await expect(page.locator(`tr[data-transfer="torrents/${id}"]`)).toHaveCount(0)
		await expect
			.poll(async () => {
				const gone = await page.request.get(`/api/v1/downloads/transfers/torrents/${id}`)

				return gone.status()
			})
			.toBe(404)

		const rows = await ledger(page)
		const removed = rows.find((row) => row.playbook === 'remove-with-data' && row.target.id === id)

		expect(removed?.service).toBe('downloads')
		expect(removed?.status).toBe('succeeded')
	})

	test('with scripts off, removing with data asks on a page of its own first', async ({
		browser,
	}) => {
		test.setTimeout(180_000)

		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await signIn(page)

		const id = await openTransfer(page, 'daemon', 'seeding')

		await page.locator('[data-action="remove-with-data"]').click()

		const asking = page.locator('[data-confirming="remove-with-data"]')

		await expect(asking).toBeVisible()
		// Nothing is removed before the person confirms
		const before = await ledger(page)

		expect(before.some((row) => row.target.id === id)).toBe(false)

		await asking.getByRole('button', { name: 'Remove and delete' }).click()

		await expect(page).toHaveURL(/\/downloads\?removed=delete$/u)
		await expect(page.locator('[data-removed="delete"]')).toBeVisible()

		const after = await ledger(page)
		const removed = after.find((row) => row.playbook === 'remove-with-data' && row.target.id === id)

		expect(removed?.status).toBe('succeeded')

		await context.close()
	})

	test('no list offers to select every transfer, or to remove them with their data', async ({
		page,
	}) => {
		test.setTimeout(120_000)

		await signIn(page)
		await page.goto('/downloads')

		await expect(page.locator('tr[data-transfer]').first()).toBeVisible({ timeout: 90_000 })
		await expect(page.locator('input[type="checkbox"]')).toHaveCount(0)
		await expect(page.getByText(/select all/iu)).toHaveCount(0)
		await expect(page.locator('[data-action="remove-with-data"]')).toHaveCount(0)

		// The one that seeded is gone since the test before: a removed transfer leaves the list
		await openTransfer(page, 'daemon', 'downloading')

		await expect(page.locator('input[type="checkbox"]')).toHaveCount(0)
		await expect(page.getByText(/select all/iu)).toHaveCount(0)
		await expect(page.locator('[data-action="remove-with-data"]')).toHaveCount(1)
	})

	test('a link to a download that is gone shows what is there, and a refused control still says why', async ({
		page,
	}) => {
		await signIn(page)
		await page.goto('/downloads?reference=t0000000000000000')

		await expect(page.getByText('That download is no longer in its client.')).toBeVisible()
		await expect(page.locator('tr[data-transfer]').first()).toBeVisible()

		// A panel's form posts to the address the page has, the stale reference with it
		const refused = await page.request.post('/downloads?reference=t0000000000000000', {
			headers: { Origin: new URL(page.url()).origin },
			form: { client: 'torrents', control: 'speedLimits', download: 'fast', upload: '' },
		})

		const said = await refused.text()

		expect(refused.status()).toBe(400)
		expect(said).toContain('Enter each limit in KiB/s as a whole number')
		expect(said).not.toContain('That download is no longer in its client.')
	})

	test('a link to a download opens it whatever state the list is narrowed to', async ({ page }) => {
		test.setTimeout(120_000)

		await signIn(page)
		const id = await openTransfer(page, 'daemon', 'downloading')
		// The page watches the topic of its transfer, which ends in the reference a link names
		const [reference] = /(?<=downloads\.transfer\.)t[\da-f]{16}/u.exec(await page.content()) ?? []

		await page.goto(`/downloads?reference=${reference}&state=seeding`)

		await expect(page).toHaveURL(new RegExp(`/downloads/daemon/${id}$`, 'u'))
	})
})
