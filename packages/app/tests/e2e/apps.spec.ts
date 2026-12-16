import { expect, type Page, test } from '@playwright/test'
import * as v from 'valibot'

import { setUp, signIn } from './account'
import { SERVICES } from './apps'
import { DESIRED } from './changed-apps'

/** The qBittorrent mock the panel controls, and the key it takes. */
const qbittorrent = {
	url: `http://127.0.0.1:${DESIRED.ports.qbittorrent}`,
	headers: { Authorization: `Bearer ${SERVICES.keys.QBITTORRENT_API_KEY}` },
}

const Preferences = v.looseObject({ dl_limit: v.number() })

/** The mock client's download limit, as its own API reads it. */
async function downloadLimit(page: Page): Promise<number> {
	const read = await page.request.get(`${qbittorrent.url}/api/v2/app/preferences`, {
		headers: qbittorrent.headers,
	})

	const body: unknown = await read.json()

	return v.parse(Preferences, body).dl_limit
}

// A server and a database of their own, reading the desired-state spec's mocks; nothing here
// changes them
test.describe('apps', () => {
	test.describe.configure({ mode: 'serial' })

	test('the apps page leads to what changed outside octarr', async ({ page }) => {
		await setUp(page)

		await page.goto('/apps')
		await page.getByRole('link', { name: 'outside changes' }).click()

		await expect(page).toHaveURL('/apps/changes')
		await expect(page.getByRole('heading', { name: 'Outside changes' })).toBeVisible()
		await expect(page.getByRole('button', { name: 'Check now' })).toBeVisible()
	})

	test("a client's panel shows what octarr wants of it and asks the kernel to change it", async ({
		page,
	}) => {
		// The healer reads the clients on its first check, a while after the engine starts
		test.setTimeout(150_000)
		await signIn(page)

		await expect
			.poll(
				async () => {
					await page.goto('/downloads')

					return page.locator('[data-controls="qbittorrent"]').count()
				},
				{ timeout: 120_000, intervals: [2000] },
			)
			.toBe(1)

		const wanted = page.locator('[data-desired-client="qbittorrent"]')

		await expect(wanted).toContainText('tun0')
		// No control sets the interface: octarr binds a client to the tunnel on its own
		await expect(page.locator('[data-controls] [name="interface"]')).toHaveCount(0)

		const limit = await downloadLimit(page)

		const controls = page.locator('[data-controls="qbittorrent"]')

		await controls.getByLabel('Down limit, KiB/s').fill('2048')
		await controls.getByRole('button', { name: 'Set limits' }).click()

		// Every playbook starts by only observing: the limit is written down, not sent
		await expect(page.locator('[data-control-done]')).toHaveAttribute(
			'data-control-done',
			'observed',
		)

		expect(await downloadLimit(page)).toBe(limit)

		await page.goto('/downloads')
		await controls.getByLabel('Down limit, KiB/s').fill('a lot')
		await controls.getByRole('button', { name: 'Set limits' }).click()
		await expect(page.getByRole('alert')).toContainText('whole number')
	})
})
