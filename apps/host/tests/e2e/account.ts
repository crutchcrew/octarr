import { expect, type Page } from '@playwright/test'

import { SETUP_CODE } from '../../playwright.config'

export const USERNAME = 'alex'

export const PASSWORD = 'correct horse battery'

/** Makes the first account on a fresh install, which signs the page's browser in as its admin. */
export async function setUp(page: Page): Promise<void> {
	await page.goto('/setup')
	await page.getByLabel('Setup code').fill(SETUP_CODE)
	await page.getByLabel('Username', { exact: true }).fill(USERNAME)
	await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
	await page.getByRole('button', { name: 'Create account' }).click()

	await expect(page).toHaveURL('/')
}

/** Signs the page's browser in with the password. */
export async function signIn(page: Page): Promise<void> {
	await page.goto('/login')
	await page.getByLabel('Username', { exact: true }).fill(USERNAME)
	await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
	await page.getByRole('button', { name: 'Sign in', exact: true }).click()

	await expect(page).toHaveURL('/')
}
