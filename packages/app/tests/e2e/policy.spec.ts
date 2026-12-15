import { expect, test, type Page, type Response } from '@playwright/test'

import { PASSWORD, setUp, USERNAME } from './account'

/** What went wrong on a page: policy violations and errors in its console. */
interface Watch {
	problems: string[]
}

/**
 * Collects every Content-Security-Policy violation and console error of `page`, from its first
 * document on. A violation is also caught in the page itself and said in its console: Playwright
 * adds that listener before any of the page's own code, and the policy doesn't apply to it.
 */
async function watch(page: Page): Promise<Watch> {
	const seen: Watch = { problems: [] }

	await page.addInitScript(() => {
		document.addEventListener('securitypolicyviolation', (event) => {
			// oxlint-disable-next-line no-console -- The console is where the test hears of it
			console.error(
				`policy: ${event.violatedDirective} blocked ${event.blockedURI} at ${event.sourceFile}:${event.lineNumber}`,
			)
		})
	})
	page.on('console', (message) => {
		if (message.type() === 'error') {
			seen.problems.push(message.text())
		}
	})
	page.on('pageerror', (error) => {
		seen.problems.push(`page: ${error.message}`)
	})

	return seen
}

async function plugIn(page: Page): Promise<void> {
	const client = await page.context().newCDPSession(page)

	await client.send('WebAuthn.enable')
	await client.send('WebAuthn.addVirtualAuthenticator', {
		options: {
			protocol: 'ctap2',
			transport: 'internal',
			hasResidentKey: true,
			hasUserVerification: true,
			isUserVerified: true,
			automaticPresenceSimulation: true,
		},
	})
}

/**
 * The account page and a passkey. A refused form isn't part of the walk: its page comes with a
 * 4xx status, which the browser reports in the console as a resource that failed.
 */
async function walkAccount(page: Page): Promise<void> {
	await page.goto('/settings/account')
	await page.getByLabel('Passkey name').fill('Walk key')
	await page.getByRole('button', { name: 'Add a passkey' }).click()
	await expect(page.getByRole('list', { name: 'Your passkeys' })).toContainText('Walk key')
}

/** Signs out, in with the passkey, out again, and in with the password. */
async function walkSignIn(page: Page): Promise<void> {
	await page.getByRole('button', { name: 'Sign out' }).click()
	await expect(page).toHaveURL('/login')
	await page.getByRole('button', { name: 'Sign in with a passkey' }).click()
	await expect(page).toHaveURL('/')
	await page.getByRole('button', { name: 'Sign out' }).click()
	await page.getByLabel('Username', { exact: true }).fill(USERNAME)
	await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
	await page.getByRole('button', { name: 'Sign in', exact: true }).click()
	await expect(page).toHaveURL('/')
}

/** The tokens page, a token, and its dialog opened, dismissed, then agreed to. */
async function walkTokens(page: Page): Promise<void> {
	await page.getByLabel('Name').fill('walk')
	await page.getByRole('button', { name: 'Create token' }).click()
	await expect(page.getByLabel('New token')).toHaveValue(/^oct_/u)
	await page.getByRole('button', { name: 'Revoke walk' }).click()
	await expect(page.getByRole('alertdialog')).toBeVisible()
	await page.keyboard.press('Escape')
	await expect(page.getByRole('alertdialog')).toBeHidden()
	await page.getByRole('button', { name: 'Revoke walk' }).click()
	await page.getByRole('alertdialog').getByRole('button', { name: 'Revoke' }).click()
	await expect(page.getByRole('status')).toHaveText('Revoked walk.')
}

/** The nonce the policy of a page names, which must be the one the page carries. */
async function nonceOfPage(page: Page, response: Response | null): Promise<string> {
	const policy = (await response?.headerValue('content-security-policy')) ?? ''
	const named = /script-src 'self' 'nonce-(?<nonce>[\w+/=-]+)';/u.exec(policy)?.groups?.nonce ?? ''

	const carried = await page
		.locator('meta[property="csp-nonce"]')
		.evaluate((meta) => (meta instanceof HTMLElement ? meta.nonce : ''))

	expect(policy).not.toContain('unsafe-inline')
	expect(policy).not.toContain('unsafe-eval')
	expect(named).toHaveLength(24)
	expect(carried).toBe(named)

	return named
}

// A server and a database of its own: the walk makes the account
test.describe('content security policy', () => {
	test.describe.configure({ mode: 'serial' })

	test('every page works under the policy, with nothing refused and no error', async ({ page }) => {
		const seen = await watch(page)
		await plugIn(page)

		await setUp(page)
		const first = await nonceOfPage(page, await page.reload())
		const second = await nonceOfPage(page, await page.reload())
		await walkAccount(page)
		await walkSignIn(page)
		await nonceOfPage(page, await page.goto('/apps'))
		await nonceOfPage(page, await page.goto('/ledger'))
		await nonceOfPage(page, await page.goto('/decisions'))
		await nonceOfPage(page, await page.goto('/account/events'))
		await page.getByRole('button', { name: 'Publish a test event' }).click()
		await expect(page.getByRole('status')).toContainText('Published core.test')
		await nonceOfPage(page, await page.goto('/account/tokens'))
		await walkTokens(page)

		expect(second).not.toBe(first)
		expect(seen.problems).toEqual([])
	})

	test('an inline script without the nonce is refused, which the walk would have seen', async ({
		page,
	}) => {
		const seen = await watch(page)
		await page.goto('/login')

		// What an injected script would be: the policy refuses it, and the watch reports it
		await page.evaluate(() => {
			const script = document.createElement('script')
			script.textContent = 'document.title = "ran"'
			document.head.append(script)
		})

		await expect.poll(() => seen.problems.length).toBeGreaterThan(0)
		expect(await page.title()).not.toBe('ran')
		expect(seen.problems.join('\n')).toContain('script-src')
	})
})
