import { expect, test, type Page } from '@playwright/test'
import * as v from 'valibot'

import { setUp, signIn } from './account'

const TOKEN = /^oct_[0-9a-f]{16}_[\w-]{43}$/u

/** Makes a token on the tokens page and returns it, as the page shows it that one time. */
async function makeToken(page: Page, name: string): Promise<string> {
	await page.goto('/account/tokens')
	await page.getByLabel('Name').fill(name)
	await page.getByRole('button', { name: 'Create token' }).click()

	await expect(page.getByRole('status')).toHaveText("Copy this token now. It won't be shown again.")

	return page.getByLabel('New token').inputValue()
}

const ApiError = v.object({ code: v.string() })

/** What `/api/v1/` answers `token` with, for a path no route takes. */
async function tryToken(page: Page, token: string): Promise<{ status: number; code: string }> {
	const response = await page.request.get('/api/v1/nothing-here', {
		headers: { Authorization: `Bearer ${token}` },
	})

	const { code } = v.parse(ApiError, await response.json())

	return { status: response.status(), code }
}

// A server and a database of its own for the file: the first test makes the account
test.describe('API tokens', () => {
	test.describe.configure({ mode: 'serial' })

	test('an admin makes a token, sees it once, and it opens /api/v1/', async ({ page }) => {
		await setUp(page)

		await page.goto('/settings/account')
		await page.getByRole('link', { name: 'API tokens' }).click()
		await expect(page).toHaveURL('/account/tokens')
		await expect(page.getByText('No tokens yet.')).toBeVisible()
		// A new token reads and acts on the first tier unless told otherwise
		await expect(page.getByRole('checkbox', { name: 'read' })).toBeChecked()
		await expect(page.getByRole('checkbox', { name: 'act:a1' })).toBeChecked()
		await expect(page.getByRole('checkbox', { name: 'act:a2' })).not.toBeChecked()
		const token = await makeToken(page, 'ci')

		expect(token).toMatch(TOKEN)
		expect(await tryToken(page, token)).toEqual({ status: 404, code: 'not_found' })
		const row = page.locator('tr', { hasText: 'ci' })
		await expect(row).toContainText('Active')
		await expect(row).toContainText('read')

		// The form's answer was a redirect: a reload asks for the page again, makes no second
		// token and shows the first no more
		await expect(page).toHaveURL(/\/account\/tokens\?made=[\w-]+$/u)
		await page.reload()
		expect(await page.content()).not.toContain(token.slice(21))
		await expect(page.getByLabel('New token')).toHaveCount(0)
		await expect(page.getByRole('status')).toContainText("can't be shown again")
		await expect(page.locator('tr', { hasText: 'ci' })).toHaveCount(1)
	})

	test('a refused token keeps what was typed and says why', async ({ page }) => {
		await signIn(page)
		await page.goto('/account/tokens')

		await page.getByLabel('Name').fill('nothing')
		await page.getByRole('checkbox', { name: 'read' }).uncheck()
		await page.getByRole('checkbox', { name: 'act:a1' }).uncheck()
		await page.getByRole('button', { name: 'Create token' }).click()

		await expect(page.getByRole('alert')).toHaveText('A token needs at least one scope.')
		await expect(page.getByLabel('Name')).toHaveValue('nothing')
		await expect(page.getByRole('checkbox', { name: 'read' })).not.toBeChecked()
	})

	test('revoking asks in a dialog that keeps the keyboard, then ends the token', async ({
		page,
	}) => {
		await signIn(page)
		const token = await makeToken(page, 'dialog')
		const trigger = page.getByRole('button', { name: 'Revoke dialog' })
		const dialog = page.getByRole('alertdialog', { name: 'Revoke dialog?' })

		await expect(trigger).toHaveAttribute('aria-haspopup', 'dialog')
		await trigger.click()
		await expect(dialog).toBeVisible()
		await expect(dialog).toHaveAttribute('aria-modal', 'true')
		await expect(dialog).toHaveAccessibleDescription(
			"Scripts that use it stop working at once. You can't undo this.",
		)
		// It opens on the answer that does nothing, and Tab stays inside
		await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused()
		await page.keyboard.press('Tab')
		await expect(dialog.getByRole('button', { name: 'Revoke' })).toBeFocused()
		await page.keyboard.press('Tab')
		await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused()
		await page.keyboard.press('Escape')
		await expect(dialog).toBeHidden()
		await expect(trigger).toBeFocused()
		expect(await tryToken(page, token)).toEqual({ status: 404, code: 'not_found' })

		await page.keyboard.press('Enter')
		await expect(dialog).toBeVisible()
		await dialog.getByRole('button', { name: 'Revoke' }).click()

		await expect(page.getByRole('status')).toHaveText('Revoked dialog.')
		await expect(page.locator('tr', { hasText: 'dialog' })).toContainText('Revoked')
		expect(await tryToken(page, token)).toEqual({ status: 401, code: 'token_revoked' })
	})

	test('without scripts the dialog stays shut, and the page asks instead', async ({ browser }) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()
		await signIn(page)
		const token = await makeToken(page, 'plain')
		const trigger = page.getByRole('button', { name: 'Revoke plain' })

		// Nothing of the dialog shows or is announced before its elements upgrade
		await expect(page.getByRole('alertdialog')).toHaveCount(0)
		await expect(page.getByText('Revoke plain?')).toBeHidden()
		await expect(trigger).toHaveAttribute('type', 'submit')
		await expect(trigger).not.toHaveAttribute('aria-haspopup')

		await trigger.click()
		await expect(page).toHaveURL(/\/account\/tokens\?revoke=[0-9a-f]{16}$/u)
		await expect(page.getByRole('heading', { name: 'Revoke plain?' })).toBeVisible()
		await page.getByRole('link', { name: 'Cancel' }).click()
		await expect(page).toHaveURL('/account/tokens')
		expect(await tryToken(page, token)).toEqual({ status: 404, code: 'not_found' })

		await trigger.click()
		await page.getByRole('button', { name: 'Revoke', exact: true }).first().click()

		await expect(page.getByRole('status')).toHaveText('Revoked plain.')
		expect(await tryToken(page, token)).toEqual({ status: 401, code: 'token_revoked' })
		await context.close()
	})

	test('a token opens no page, and the pages are for admins', async ({ page }) => {
		await signIn(page)
		const token = await makeToken(page, 'pages')
		await page.context().clearCookies()

		const home = await page.request.get('/account/tokens', {
			headers: { Authorization: `Bearer ${token}` },
			maxRedirects: 0,
		})

		expect(home.status()).toBe(303)
		expect(home.headers().location).toBe('/login?next=%2Faccount%2Ftokens')
	})
})
