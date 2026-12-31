import { expect, type Locator, type Page, test } from '@playwright/test'

import { setUp, signIn } from './account'

/* A title's name as the shelf has it. */
const NAME = '[data-slot="shelf-item-name"]'

function card(page: Page, title: string): Locator {
	return page.locator('[data-title]').filter({ has: page.locator(NAME, { hasText: title }) })
}

/** The titles listed, whatever their order. */
async function listed(page: Page): Promise<string[]> {
	const names = await page.locator(NAME).allInnerTexts()

	return names.toSorted()
}

/** The sign on a poster is a picture, and says its status to a screen reader. */
async function expectSign(title: Locator, status: string, sign: string): Promise<void> {
	await expect(title).toHaveAttribute('data-status', status)
	await expect(title.locator('summary').getByRole('img', { name: sign, exact: true })).toBeVisible()
}

/** Opens a title's own page with a click on its poster. */
async function openPage(page: Page, title: string): Promise<void> {
	const box = await card(page, title).boundingBox()

	await page.mouse.click((box?.x ?? 0) + 40, (box?.y ?? 0) + 40)
	await expect(page.getByRole('heading', { level: 1, name: title })).toBeVisible()
}

// A server and a database of their own, reading a mock Sonarr, Radarr and qBittorrent that hold
// one title for each state Home can show
test.describe('library', () => {
	test.describe.configure({ mode: 'serial' })

	test('Home fills with movies and shows, each with its status', async ({ page }) => {
		// The first read of the apps may take longer than a test has
		test.setTimeout(90_000)

		await setUp(page)

		await expect(page.getByRole('heading', { level: 1, name: 'Library' })).toBeVisible()
		// The page fills in by itself once the first read is done, at the first tab with a title
		await expect(page.locator('[data-title]')).toHaveCount(6, { timeout: 60_000 })

		const movies = [
			['Quiet Orchard', 'available', 'Available'],
			['The Long Tide', 'downloading', 'Downloading, 42%'],
			['Night Ferry', 'import_blocked', 'Import blocked'],
			['Copper Sky', 'missing', 'Missing'],
			['Winter Signal', 'upcoming', 'Upcoming'],
			['Paper Lanterns', 'unmonitored', 'Not monitored'],
		] as const

		const shows = [
			['Saltmarsh', 'downloading', 'Downloading, 75%'],
			['Harbour Lights', 'failed', 'Download failed'],
			['Glass Mountain', 'available', 'Available'],
		] as const

		await Promise.all(
			movies.map(async ([title, status, sign]) => expectSign(card(page, title), status, sign)),
		)
		await page.goto('/?tab=shows')
		await Promise.all(
			shows.map(async ([title, status, sign]) => expectSign(card(page, title), status, sign)),
		)
	})

	test('the tabs split the library by what it holds', async ({ page }) => {
		await signIn(page)

		const tabs = page.getByRole('navigation', { name: 'Library' })

		await expect(tabs.getByRole('link')).toHaveText([
			/^\s*Movies\s+6\s*$/u,
			/^\s*TV shows\s+3\s*$/u,
			/^\s*Anime\s+1\s*$/u,
		])
		await expect(tabs.getByRole('link', { name: 'Movies' })).toHaveAttribute('aria-current', 'page')
		// What needs a look under another tab is told from here
		await expect(page.locator('[data-tab="shows"]').getByRole('img')).toBeVisible()

		await tabs.getByRole('link', { name: 'TV shows' }).click()
		await expect(tabs.getByRole('link', { name: 'TV shows' })).toHaveAttribute(
			'aria-current',
			'page',
		)
		expect(await listed(page)).toEqual(['Glass Mountain', 'Harbour Lights', 'Saltmarsh'])

		await tabs.getByRole('link', { name: 'Anime' }).click()
		await expect(page.locator('[data-title]')).toHaveCount(1)
		expect(await listed(page)).toEqual(['Little Comet'])
	})

	test('a status narrows the library, and lets go when asked again', async ({ page }) => {
		await signIn(page)

		const filters = page.getByRole('navigation', { name: 'Status' })

		await filters.getByRole('link', { name: 'Import blocked' }).click()
		await expect(page.locator('[data-title]')).toHaveCount(1)
		expect(await listed(page)).toEqual(['Night Ferry'])
		// Only the one asked for spells its name out
		await expect(filters.getByText('Import blocked')).toBeVisible()
		await expect(filters.getByText('Missing')).toHaveCount(0)

		await filters.getByRole('link', { name: 'Import blocked' }).click()
		await expect(page.locator('[data-title]')).toHaveCount(6)

		await page.goto('/?tab=movies&status=issues')
		expect(await listed(page)).toContain('Night Ferry')
		expect(await listed(page)).not.toContain('Quiet Orchard')

		await page.goto('/?tab=shows&status=issues')
		expect(await listed(page)).toContain('Harbour Lights')

		// A show counts for a status when any of its episodes has it
		await page.goto('/?tab=shows&status=missing')
		expect(await listed(page)).toContain('Harbour Lights')
	})

	test('a search finds a title in whichever tab holds it', async ({ page }) => {
		await signIn(page)

		await page.getByRole('searchbox', { name: 'Title' }).fill('harbour')
		await page.keyboard.press('Enter')
		await expect(page.locator('[data-tab="shows"]')).toHaveAttribute('aria-current', 'page')
		expect(await listed(page)).toEqual(['Harbour Lights'])

		await page.goto('/?q=nothing+is+called+this')
		await expect(page.locator('[data-library-empty]')).toContainText('Nothing matches')
	})

	test('a card lifts under the pointer and unfolds over what is below it', async ({ page }) => {
		await signIn(page)

		const tide = card(page, 'The Long Tide')
		const panel = tide.locator('[data-title-panel]')
		const last = page.locator('[data-title]').last()
		const before = await last.boundingBox()

		await expect(panel).toBeHidden()
		await tide.hover()
		await expect(tide.locator('[data-flow-text]')).toHaveText(/^\s*42%, .+\/s, .+ left\s*$/u)
		await expect(panel).toBeVisible()
		// Nothing else on the shelf moves
		expect(await last.boundingBox()).toEqual(before)

		// The list is asked for again as downloads go on, and the card stays up
		await page.waitForResponse((response) => new URL(response.url()).pathname === '/')
		await expect(panel).toBeVisible()

		const ferry = card(page, 'Night Ferry')

		await page.mouse.move(0, 0)
		await expect(panel).toBeHidden()
		await ferry.hover()
		// A few words here. The whole of it is on the movie's own page
		await expect(ferry.locator('[data-reason]')).toHaveText(/^\s*Needs unpacking\s*$/u)
	})

	test('a key opens a card too, one at a time', async ({ page }) => {
		await signIn(page)

		const tide = card(page, 'The Long Tide')
		const ferry = card(page, 'Night Ferry')

		await tide.locator('summary').press('Enter')
		await expect(tide.locator('[data-title-panel]')).toBeVisible()
		// An update leaves it open
		await page.waitForResponse((response) => new URL(response.url()).pathname === '/')
		await expect(tide.locator('[data-title-panel]')).toBeVisible()

		await ferry.locator('summary').press('Enter')
		await expect(ferry.locator('[data-title-panel]')).toBeVisible()
		await expect(tide.locator('[data-title-panel]')).toBeHidden()

		await ferry.getByRole('link', { name: 'Details' }).press('Enter')
		await expect(page.getByRole('heading', { level: 1, name: 'Night Ferry' })).toBeVisible()
	})

	test('a tap opens a card where nothing hovers', async ({ browser, baseURL }) => {
		const context = await browser.newContext({
			baseURL,
			hasTouch: true,
			isMobile: true,
			viewport: { width: 390, height: 844 },
		})

		const page = await context.newPage()

		await signIn(page)

		const ferry = card(page, 'Night Ferry')

		await ferry.locator('summary').tap()
		await expect(ferry.locator('[data-reason]')).toBeVisible()
		await expect(page).toHaveURL(/\/$/u)
		await ferry.getByRole('link', { name: 'Details' }).tap()
		await expect(page.getByRole('heading', { level: 1, name: 'Night Ferry' })).toBeVisible()
		await context.close()
	})

	test('a show opens down to each episode and what is wrong with it', async ({ page }) => {
		await signIn(page)
		await page.goto('/?tab=shows')
		await openPage(page, 'Harbour Lights')
		await expect(page.locator('[data-episode]')).toHaveCount(4)

		const failed = page.locator('[data-episode="2103"]')

		await expect(failed.getByRole('img', { name: 'Download failed' })).toBeVisible()
		await expect(failed.locator('[data-problems]')).toBeHidden()
		await failed.locator('summary').click()
		await expect(failed.locator('[data-item-status]')).toHaveText('Download failed')
		await expect(failed.locator('[data-problems]')).toBeVisible()

		await page.locator('[data-filter="missing"]').click()
		await expect(page.locator('[data-episode]')).toHaveCount(1)
		await expect(page.locator('[data-episode="2104"]')).toBeVisible()

		// Back leads to the tab the show is under
		await page
			.getByRole('navigation', { name: 'Back' })
			.getByRole('link', { name: 'TV shows' })
			.click()
		await expect(page.locator('[data-tab="shows"]')).toHaveAttribute('aria-current', 'page')
	})

	test('the episodes of one season pack all show its download', async ({ page }) => {
		await signIn(page)
		await page.goto('/?tab=shows')
		await openPage(page, 'Saltmarsh')
		await expect(page.locator('[data-season]')).toHaveCount(2)

		await Promise.all(
			[1203, 1204, 1205].map(async (episode) =>
				expect(
					page
						.locator(`[data-episode="${episode}"]`)
						.getByRole('img', { name: 'Downloading, 75%' }),
				).toBeVisible(),
			),
		)

		// Nothing in the first season needs a look, so it stays closed until it is asked for
		await expect(page.locator('[data-episode="1101"]')).toBeHidden()
		await page.locator('[data-season="1"] > summary').click()
		await expect(page.locator('[data-episode="1101"]')).toBeVisible()
	})

	test('a movie says why its import is blocked', async ({ page }) => {
		await signIn(page)
		await openPage(page, 'Night Ferry')

		await expect(page.locator('[data-item-status]')).toHaveText('Import blocked')
		await expect(page.locator('[data-problems]')).toContainText(
			'No files found are eligible for import',
		)
	})

	test('a title that is gone leaves a page that was open on it', async ({ page }) => {
		await signIn(page)

		const path = '/library/radarr/movie/99999'
		const visit = await page.request.get(path)
		const update = await page.request.get(path, { headers: { 'Oc-Fragment': '1' } })

		expect(visit.status()).toBe(404)
		// The open page takes an update only when it came with a 2xx
		expect(update.status()).toBe(200)
		expect(await update.text()).toContain('data-title-failed')
	})

	test('a poster comes through the engine, and a stranger gets none', async ({ page, request }) => {
		const refused = await request.get('/api/v1/healer/poster/radarr/movie/1')

		expect(refused.status()).toBe(401)

		await signIn(page)

		const poster = await page.request.get('/api/v1/healer/poster/radarr/movie/1')

		expect(poster.status()).toBe(200)
		expect(poster.headers()['content-type']).toBe('image/png')
	})
})
