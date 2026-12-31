import { expect, test, type APIResponse, type Page } from '@playwright/test'

import { SETUP_CODE } from '../../playwright.config'

const USERNAME = 'alex'

const PASSWORD = 'correct horse battery'

const NEW_PASSWORD = 'staple battery horse'

async function signIn(page: Page, password: string): Promise<void> {
	await page.getByLabel('Username', { exact: true }).fill(USERNAME)
	await page.getByLabel('Password', { exact: true }).fill(password)
	await page.getByRole('button', { name: 'Sign in', exact: true }).click()
}

/** Posts a wrong password for a username nobody has, as the sign-in form would. */
async function failedSignIn(page: Page, username = 'ghost'): Promise<APIResponse> {
	return page.request.post('/login', {
		form: { username, password: 'not the password' },
		headers: { Origin: new URL(page.url()).origin },
	})
}

// One server and one database for the file: each test builds on what the ones before it did
test.describe('accounts', () => {
	test.describe.configure({ mode: 'serial' })

	test('a fresh install sends every page to setup', async ({ page }) => {
		await page.goto('/')

		await expect(page).toHaveURL('/setup')
		await expect(page.getByRole('heading', { name: 'Set up octarr' })).toBeVisible()

		await page.goto('/login')

		await expect(page).toHaveURL('/setup')
	})

	test('setup refuses a wrong code and a short password', async ({ page }) => {
		await page.goto('/setup')
		await page.getByLabel('Setup code').fill('not-the-code')
		await page.getByLabel('Username', { exact: true }).fill(USERNAME)
		await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
		await page.getByRole('button', { name: 'Create account' }).click()

		await expect(page.getByRole('alert')).toHaveText("That setup code isn't right.")
		await expect(page.getByLabel('Username', { exact: true })).toHaveValue(USERNAME)
		// The code is a secret: the page that refuses it doesn't send it back
		await expect(page.getByLabel('Setup code')).toHaveValue('')

		// The browser's own check stops a short password before it is sent, so post it directly
		const response = await page.request.post('/setup', {
			form: { code: SETUP_CODE, username: USERNAME, password: 'short' },
			headers: { Origin: new URL(page.url()).origin },
		})

		expect(response.status()).toBe(422)
		expect(response.headers()['cache-control']).toBe('private, no-store')
		expect(await response.text()).toContain('Use at least 10 characters.')
	})

	test('setup creates the first account and signs it in', async ({ page }) => {
		await page.goto('/setup')
		await page.getByLabel('Setup code').fill(SETUP_CODE)
		await page.getByLabel('Username', { exact: true }).fill(USERNAME)
		await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
		await page.getByRole('button', { name: 'Create account' }).click()

		await expect(page).toHaveURL('/')
		await expect(page.getByRole('heading', { name: 'Library' })).toBeVisible()
		await expect(page.getByRole('link', { name: USERNAME })).toBeVisible()

		const [cookie] = await page.context().cookies()

		expect(cookie).toMatchObject({ name: 'octarr_session', httpOnly: true, sameSite: 'Lax' })
	})

	test('setup is closed once an account exists', async ({ page }) => {
		await page.goto('/setup')

		await expect(page).toHaveURL('/login')

		const response = await page.request.post('/setup', {
			form: { code: SETUP_CODE, username: 'second', password: PASSWORD },
			headers: { Origin: new URL(page.url()).origin },
			maxRedirects: 0,
		})

		expect(response.status()).toBe(303)
		expect(response.headers().location).toBe('/login')
	})

	test('a signed-out visit returns to the page it wanted after signing in', async ({ page }) => {
		await page.goto('/settings/account')

		await expect(page).toHaveURL('/login?next=%2Fsettings%2Faccount')

		await signIn(page, PASSWORD)

		await expect(page).toHaveURL('/settings/account')
		await expect(page.getByRole('heading', { name: 'Account' })).toBeVisible()
	})

	test('a wrong password is refused with the same message as an unknown user', async ({ page }) => {
		await page.goto('/login')
		await signIn(page, 'not the password')

		await expect(page.getByRole('alert')).toHaveText("That username and password don't match.")
		await expect(page).toHaveURL('/login')
		await expect(page.getByLabel('Username', { exact: true })).toHaveValue(USERNAME)

		await page.getByLabel('Username', { exact: true }).fill('nobody')
		await page.getByLabel('Password', { exact: true }).fill('not the password')
		await page.getByRole('button', { name: 'Sign in', exact: true }).click()

		await expect(page.getByRole('alert')).toHaveText("That username and password don't match.")
	})

	test('repeated failures for one username have to wait', async ({ page }) => {
		await page.goto('/login')

		const statuses: number[] = []

		for (let count = 0; count < 6; count += 1) {
			// oxlint-disable-next-line eslint/no-await-in-loop -- The attempts must arrive one after another
			const response = await failedSignIn(page)

			statuses.push(response.status())
		}

		expect(statuses).toEqual([401, 401, 401, 401, 401, 429])

		const limited = await failedSignIn(page)

		expect(await limited.text()).toContain('Too many attempts.')
	})

	test('attempts sent at the same moment count against the limit too', async ({ page }) => {
		await page.goto('/login')

		const responses = await Promise.all(
			Array.from({ length: 8 }, async () => failedSignIn(page, 'burst')),
		)

		const statuses = responses.map((response) => response.status()).toSorted((a, b) => a - b)

		expect(statuses).toEqual([401, 401, 401, 401, 401, 429, 429, 429])
	})

	test('sign-in works with JavaScript turned off', async ({ browser }) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await page.goto('/login')
		await signIn(page, PASSWORD)

		await expect(page).toHaveURL('/')
		await expect(page.getByRole('heading', { name: 'Library' })).toBeVisible()

		await context.close()
	})

	test('a post from another site is refused', async ({ page }) => {
		await page.goto('/login')
		await signIn(page, PASSWORD)

		await expect(page).toHaveURL('/')

		const response = await page.request.post('/logout', {
			headers: { Origin: 'https://evil.example' },
			maxRedirects: 0,
		})

		expect(response.status()).toBe(403)

		// Still signed in: the refused post changed nothing
		await page.goto('/settings/account')

		await expect(page.getByRole('heading', { name: 'Account' })).toBeVisible()
	})

	test('a body larger than any form here is refused before it is read', async ({ page }) => {
		await page.goto('/login')

		const response = await page.request.post('/login', {
			form: { username: 'ghost', password: 'x'.repeat(300 * 1024) },
			headers: { Origin: new URL(page.url()).origin },
		})

		expect(response.status()).toBe(413)
	})

	test('changing the password signs out the other devices', async ({ page, browser }) => {
		const other = await browser.newContext()
		const otherPage = await other.newPage()

		await otherPage.goto('/login')
		await signIn(otherPage, PASSWORD)

		await expect(otherPage).toHaveURL('/')

		await page.goto('/login')
		await signIn(page, PASSWORD)
		await page.goto('/settings/account')
		await page.getByLabel('Current password', { exact: true }).fill('not the password')
		await page.getByLabel('New password', { exact: true }).fill(NEW_PASSWORD)
		await page.getByRole('button', { name: 'Change password' }).click()

		await expect(page.getByRole('alert')).toHaveText("That isn't your current password.")

		await page.getByLabel('Current password', { exact: true }).fill(PASSWORD)
		await page.getByLabel('New password', { exact: true }).fill(NEW_PASSWORD)
		await page.getByRole('button', { name: 'Change password' }).click()

		await expect(page.getByRole('status')).toContainText('Your password is changed.')

		// This device stays signed in; the other one is out
		await page.goto('/')

		await expect(page.getByRole('heading', { name: 'Library' })).toBeVisible()

		await otherPage.goto('/')

		await expect(otherPage).toHaveURL('/login')

		await other.close()
	})

	test('signing out ends the session and the old password no longer works', async ({ page }) => {
		await page.goto('/login')
		await signIn(page, NEW_PASSWORD)

		await expect(page).toHaveURL('/')

		await page.getByRole('button', { name: 'Sign out' }).click()

		await expect(page).toHaveURL('/login')

		await page.goto('/')

		await expect(page).toHaveURL('/login')

		await signIn(page, PASSWORD)

		await expect(page.getByRole('alert')).toHaveText("That username and password don't match.")
	})
})
