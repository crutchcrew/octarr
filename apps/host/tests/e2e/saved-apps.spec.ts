import { expect, type Page, test } from '@playwright/test'

import { setUp, signIn } from './account'
import { SERVICES } from './apps'

/** The mock Sonarr of the services spec, and the key it takes. */
const sonarr = {
	url: `http://127.0.0.1:${SERVICES.ports.sonarr}`,
	// The same app by another name: a saved key is not sent there without being typed again
	elsewhere: `http://localhost:${SERVICES.ports.sonarr}`,
	key: SERVICES.keys.SONARR_API_KEY,
}

/** Fills the form that adds or changes an app and sends it. */
async function send(page: Page, url: string, key: string): Promise<void> {
	const form = page.locator('[data-app-form]')

	await form.getByLabel('Address').fill(url)
	await form.locator('#app-secret').fill(key)
	await form.getByRole('button', { name: /^Check and/u }).click()
}

// A server and a database of its own, with no config directory: every app is added on the page
test.describe('saved apps', () => {
	test.describe.configure({ mode: 'serial' })

	test('an app is added on the Apps page once it answers with its key', async ({ page }) => {
		await setUp(page)
		await page.goto('/apps')

		await expect(page.getByText('No apps yet')).toBeVisible()

		await page.locator('[data-kind="sonarr"]').click()

		await expect(page.locator('[data-app-form]').getByLabel('Name')).toHaveValue('sonarr')

		await send(page, sonarr.url, 'not-the-key')

		await expect(page.locator('[data-app-failure]')).toContainText('Nothing was saved')
		await expect(page.locator('[data-app="sonarr"]')).toHaveCount(0)
		// What was typed comes back, but never the key
		await expect(page.locator('[data-app-form]').getByLabel('Address')).toHaveValue(sonarr.url)
		await expect(page.locator('#app-secret')).toHaveValue('')

		await send(page, sonarr.url, sonarr.key)

		await expect(page.locator('[data-apps-done]')).toContainText('sonarr is saved and in use.')
		await expect(page.locator('[data-app="sonarr"]')).toContainText('Added here')
		await expect(page.locator('[data-app="sonarr"]')).toContainText('Answers')
	})

	test('a saved key is never shown again, on the page or by the API', async ({ page }) => {
		await signIn(page)
		await page.goto('/apps?edit=sonarr')

		await expect(page.locator('[data-app-form]')).toContainText('Change sonarr')
		await expect(page.locator('#app-secret')).toHaveValue('')
		expect(await page.content()).not.toContain(sonarr.key)

		const saved = await page.request.get('/api/v1/core/apps/saved')

		expect(saved.status()).toBe(200)
		expect(await saved.text()).not.toContain(sonarr.key)

		// A key is posted to the engine by the page's server alone: a browser finds no such route
		const direct = await page.request.post('/internal/core/apps/saved', {
			data: { kind: 'sonarr', name: 'other', url: sonarr.url, secret: sonarr.key },
		})

		expect(direct.status()).toBe(404)
	})

	test('a saved key stays for the same address and is asked again for another', async ({
		page,
	}) => {
		await signIn(page)
		await page.goto('/apps')
		await page.locator('[data-app="sonarr"]').getByRole('link', { name: 'Change' }).click()

		await send(page, sonarr.elsewhere, '')

		await expect(page.locator('[data-app-failure]')).toContainText('Enter the credential again')

		await send(page, sonarr.url, '')

		await expect(page.locator('[data-apps-done]')).toContainText('sonarr is saved and in use.')
		await expect(page.locator('[data-app="sonarr"]')).toContainText('Answers')
	})

	test('a look for apps answers with what it found, and a removed app is gone', async ({
		page,
	}) => {
		await signIn(page)
		await page.goto('/apps')
		await page.getByRole('button', { name: 'Look for apps' }).click()

		// What answers on this machine's usual ports is not the suite's to say: only that the look
		// came back, and that it does not offer the app that is already here
		await expect(page.locator('[data-found]')).toBeVisible({ timeout: 30_000 })
		await expect(page.locator('[data-app-find]')).not.toContainText(sonarr.url)

		await page.locator('[data-app="sonarr"]').getByRole('link', { name: 'Remove' }).click()
		await page.locator('[data-removing]').getByRole('button', { name: 'Remove' }).click()

		await expect(page.locator('[data-apps-done]')).toContainText('sonarr was removed.')
		await expect(page.locator('[data-app="sonarr"]')).toHaveCount(0)
		await expect(page.getByText('No apps yet')).toBeVisible()
	})
})
