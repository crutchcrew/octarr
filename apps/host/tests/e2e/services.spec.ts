import { write } from 'bun'
import { rmSync } from 'node:fs'
import { join } from 'node:path'

import { expect, type Page, test } from '@playwright/test'

import { SETUP_CODE } from '../../playwright.config'
import { SERVICES } from './apps'

/** Signs in as the account the first test made. Each test has a browser of its own. */
async function signIn(page: Page): Promise<void> {
	await page.goto('/login')
	await page.getByLabel('Username', { exact: true }).fill('alex')
	await page.getByLabel('Password', { exact: true }).fill('correct horse battery')
	await page.getByRole('button', { name: 'Sign in', exact: true }).click()
	await expect(page).toHaveURL('/')
}

// A server and a database of its own for the file, reading its apps from a config directory the
// suite wrote: Sonarr and Radarr for the healer, qBittorrent for downloads, all of them mocks
test.describe('services', () => {
	test.describe.configure({ mode: 'serial' })

	test('the navigation leads to both services once their apps are configured', async ({ page }) => {
		await page.goto('/setup')
		await page.getByLabel('Setup code').fill(SETUP_CODE)
		await page.getByLabel('Username', { exact: true }).fill('alex')
		await page.getByLabel('Password', { exact: true }).fill('correct horse battery')
		await page.getByRole('button', { name: 'Create account' }).click()

		await expect(page).toHaveURL('/')

		const nav = page.getByRole('navigation', { name: 'Main' })

		await expect(nav.getByRole('link')).toHaveText([
			'Home',
			'Healer',
			'Downloads',
			'Decisions',
			'Ledger',
			'Apps',
		])
	})

	test('Home shows what each service says', async ({ page }) => {
		await signIn(page)

		await expect(page.locator('[data-service="healer"]')).toContainText(
			/Watching \d+ series and \d+ movies/u,
		)
		// No Downloads page is open, so Downloads itself asks no client. Healer's reconcile pass
		// reads qBittorrent on its own schedule after the startup floor, so Home shows either
		// 2 of 2 (with qBittorrent still idle) or 3 of 3 once that pass has run.
		await expect(page.locator('[data-service="downloads"]')).toContainText('Not asked yet')
		await expect(page.locator('[data-apps]')).toContainText(/(?:2 of 2|3 of 3) apps answer\./u)

		if (await page.locator('[data-apps-idle]').isVisible()) {
			await expect(page.locator('[data-apps]')).toContainText('2 of 2 apps answer.')
			await expect(page.locator('[data-apps-idle]')).toContainText('qbittorrent')
		} else {
			await expect(page.locator('[data-apps]')).toContainText('3 of 3 apps answer.')
		}
	})

	test('Apps shows each app’s health and none of their keys', async ({ page }) => {
		await signIn(page)
		await page.goto('/apps')

		await Promise.all(
			['sonarr', 'radarr'].map(async (name) =>
				expect(page.locator(`[data-app="${name}"]`)).toContainText('Answers'),
			),
		)
		await expect(page.locator('[data-app="qbittorrent"]')).toContainText(
			/Asked only while its page is open|Answers/u,
		)

		await expect(page.locator('[data-app="sonarr"]')).toContainText(
			'Managed by config file media.toml',
		)

		const html = await page.content()

		for (const key of Object.values(SERVICES.keys)) {
			expect(html).not.toContain(key)
		}
	})

	test('a panic in one service’s route leaves the other service and the pages working', async ({
		page,
	}) => {
		await signIn(page)

		const panicked = await page.request.get('/api/v1/healer/panic')

		expect(panicked.status()).toBe(500)
		expect(await panicked.json()).toMatchObject({ error: 'service_failed', service: 'healer' })

		const downloads = await page.request.get('/api/v1/downloads/status')

		expect(downloads.status()).toBe(200)

		const healer = await page.request.get('/api/v1/healer/status')

		expect(healer.status()).toBe(200)

		await page.goto('/')

		await expect(page.locator('[data-service="downloads"]')).toContainText('Not asked yet')
	})

	test('Home and Apps are whole with scripts off', async ({ browser }) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await signIn(page)

		await expect(page.locator('[data-apps]')).toContainText(/(?:2 of 2|3 of 3) apps answer\./u)

		await page.goto('/apps')

		await expect(page.locator('[data-app="sonarr"]')).toContainText('Answers')
		await expect(page.locator('[data-app="qbittorrent"]')).toContainText(
			/Asked only while its page is open|Answers/u,
		)
		// The server writes the time in words before any script could
		await expect(page.locator('[data-config] time')).toHaveAttribute('datetime', /Z$/u)

		await context.close()
	})

	test('taking a service’s app away turns that service off and leaves the other on', async ({
		page,
	}) => {
		await signIn(page)
		await page.goto('/apps')
		await expect(page.locator('[data-app="qbittorrent"]')).toHaveCount(1)

		rmSync(join(SERVICES.dir, 'config', 'torrents.toml'))

		// The open page hears of the change on the event stream and draws the apps again, with no
		// reload. The engine looks at the directory every few seconds.
		await expect(page.locator('[data-app="qbittorrent"]')).toHaveCount(0, { timeout: 20_000 })
		await expect(page.locator('[data-missing="downloads"]')).toContainText('kind = "qbittorrent"')

		const nav = page.getByRole('navigation', { name: 'Main' })

		// The engine looks at the directory every few seconds
		await expect
			.poll(
				async () => {
					await page.goto('/')

					return nav.getByRole('link').allTextContents()
				},
				{ timeout: 20_000 },
			)
			.toEqual(['Home', 'Healer', 'Decisions', 'Ledger', 'Apps'])

		await page.goto('/downloads/')

		await expect(page).toHaveURL(/\/apps\?service=downloads&missing=qbittorrent%2Ctransmission$/u)
		await expect(page.locator('[data-off="downloads"]')).toContainText('Downloads is off')
		await expect(page.locator('[data-missing="downloads"]')).toContainText('kind = "qbittorrent"')

		await page.goto('/healer/')

		await expect(page.locator('[data-status="healer"]')).toContainText('sonarr')
	})

	test('why a service is off goes away from the open page once it is back on', async ({ page }) => {
		await signIn(page)
		await page.goto('/downloads/')
		await expect(page).toHaveURL(/\/apps\?service=downloads/u)
		await expect(page.locator('[data-off="downloads"]')).toContainText('Downloads is off')

		// From here on the page must stay the one it is: no navigation of the main frame, and the
		// mark put on its document still there at the end
		const navigations: string[] = []
		const fragments: URL[] = []

		page.on('framenavigated', (frame) => {
			if (frame === page.mainFrame()) {
				navigations.push(frame.url())
			}
		})
		page.on('request', (request) => {
			if (request.headers()['oc-fragment'] === '1') {
				fragments.push(new URL(request.url()))
			}
		})
		await page.evaluate(() => {
			document.documentElement.dataset.kept = 'yes'
		})

		const { ports, keys } = SERVICES
		const variable = Object.keys(keys).find((name) => name.startsWith('QBITTORRENT')) ?? ''

		await write(
			join(SERVICES.dir, 'config', 'torrents.toml'),
			`[[apps]]\nkind = "qbittorrent"\nname = "qbittorrent"\nurl = "http://127.0.0.1:${ports.qbittorrent}"\nkey_env = "${variable}"\n`,
		)

		await expect(page.locator('[data-app="qbittorrent"]')).toHaveCount(1, { timeout: 20_000 })
		await expect(page.locator('[data-off="downloads"]')).toHaveCount(0)
		await expect(page.locator('html')).toHaveAttribute('data-kept', 'yes')
		expect(navigations).toEqual([])
		// The region asked for the same service it was opened with, every time
		expect(fragments.length).toBeGreaterThan(0)
		expect(fragments.map((url) => `${url.pathname}${url.search}`)).toEqual(
			fragments.map(() => '/apps?service=downloads'),
		)
	})
})
