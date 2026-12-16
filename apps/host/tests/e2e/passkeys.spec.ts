import { expect, test, type APIResponse, type CDPSession, type Page } from '@playwright/test'

import { SETUP_CODE } from '../../playwright.config'

const USERNAME = 'alex'

const PASSWORD = 'correct horse battery'

const PASSKEY_BUTTON = 'Sign in with a passkey'

interface Authenticator {
	client: CDPSession
	authenticatorId: string
}

/** Gives the page an authenticator that answers every prompt by itself, as a fingerprint reader with a finger on it. */
async function plugIn(page: Page): Promise<Authenticator> {
	const client = await page.context().newCDPSession(page)

	await client.send('WebAuthn.enable')

	const { authenticatorId } = await client.send('WebAuthn.addVirtualAuthenticator', {
		options: {
			protocol: 'ctap2',
			transport: 'internal',
			hasResidentKey: true,
			hasUserVerification: true,
			isUserVerified: true,
			automaticPresenceSimulation: true,
		},
	})

	return { client, authenticatorId }
}

async function passkeysOn({ client, authenticatorId }: Authenticator) {
	const { credentials } = await client.send('WebAuthn.getCredentials', { authenticatorId })

	return credentials
}

type Held = Awaited<ReturnType<typeof passkeysOn>>

// Every test has a browser of its own, and a real authenticator outlives the browser. What the
// first test's authenticator made is kept here and put on the ones the later tests plug in.
let held: Held = []

/** Plugs in an authenticator that holds the passkey the first test made. */
async function plugInWithPasskey(page: Page): Promise<Authenticator> {
	const authenticator = await plugIn(page)

	await Promise.all(
		held.map(async (credential) =>
			authenticator.client.send('WebAuthn.addCredential', {
				authenticatorId: authenticator.authenticatorId,
				credential,
			}),
		),
	)

	return authenticator
}

async function signInWithPassword(page: Page): Promise<void> {
	await page.goto('/login')
	await page.getByLabel('Username', { exact: true }).fill(USERNAME)
	await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
	await page.getByRole('button', { name: 'Sign in', exact: true }).click()

	await expect(page).toHaveURL('/')
}

/** Posts JSON to an endpoint the way a script on one of our own pages would. */
async function post(page: Page, path: string, body = '{}'): Promise<APIResponse> {
	return page.request.post(path, {
		data: body,
		headers: { 'Content-Type': 'application/json', Origin: new URL(page.url()).origin },
		maxRedirects: 0,
	})
}

// A server and a database of its own for the file: each test builds on what the ones before it did
test.describe('passkeys', () => {
	test.describe.configure({ mode: 'serial' })

	test('a signed-in user adds a passkey and sees it listed', async ({ page }) => {
		await page.goto('/setup')
		await page.getByLabel('Setup code').fill(SETUP_CODE)
		await page.getByLabel('Username', { exact: true }).fill(USERNAME)
		await page.getByLabel('Password', { exact: true }).fill(PASSWORD)
		await page.getByRole('button', { name: 'Create account' }).click()

		await expect(page).toHaveURL('/')

		const authenticator = await plugIn(page)

		await page.goto('/settings/account')

		await expect(page.getByText('No passkeys yet.')).toBeVisible()

		await page.getByLabel('Passkey name').fill('  Test key ')
		await page.getByRole('button', { name: 'Add a passkey' }).click()

		const listed = page.getByRole('list', { name: 'Your passkeys' }).getByRole('listitem')

		await expect(listed).toHaveCount(1)
		await expect(listed).toContainText('Test key')
		await expect(listed).toContainText('Never used')

		held = await passkeysOn(authenticator)

		expect(held).toHaveLength(1)

		// The authenticator is told which passkeys the account has, and makes no second one
		await page.getByRole('button', { name: 'Add a passkey' }).click()

		await expect(page.getByRole('alert')).toHaveText(
			'This device already holds a passkey for your account.',
		)
		await expect(listed).toHaveCount(1)
	})

	test('the passkey signs in without a username and returns to the page that was wanted', async ({
		page,
	}) => {
		await plugInWithPasskey(page)
		await page.goto('/settings/account')

		await expect(page).toHaveURL('/login?next=%2Fsettings%2Faccount')

		await page.getByRole('button', { name: PASSKEY_BUTTON }).click()

		await expect(page).toHaveURL('/settings/account')
		await expect(page.getByRole('heading', { name: 'Account' })).toBeVisible()
		await expect(page.getByRole('list', { name: 'Your passkeys' })).toContainText('Last used')

		// The session cookie is the one a password opens, and the spent challenge left none behind
		const cookies = await page.context().cookies()

		expect(cookies).toHaveLength(1)
		expect(cookies[0]).toMatchObject({ name: 'octarr_session', httpOnly: true, sameSite: 'Lax' })

		await page.getByRole('button', { name: 'Sign out' }).click()

		await expect(page).toHaveURL('/login')
	})

	test('a challenge is kept from scripts and sent to the passkey endpoints only', async ({
		page,
	}) => {
		await page.goto('/login')

		const response = await post(page, '/api/passkeys/authentication/options')
		const [cookie] = await page.context().cookies()

		expect(response.status()).toBe(200)
		expect(await response.json()).toMatchObject({ rpId: 'localhost', userVerification: 'required' })
		expect(response.headers()['cache-control']).toBe('private, no-store')
		expect(cookie).toMatchObject({
			name: 'octarr_passkey_challenge',
			path: '/api/passkeys',
			httpOnly: true,
			sameSite: 'Strict',
		})
	})

	test('the endpoints for a signed-in user answer a signed-out request with a status, not a page', async ({
		page,
	}) => {
		await page.goto('/login')

		const responses = await Promise.all(
			['registration/options', 'registration/verify', 'remove'].map(async (name) =>
				post(page, `/api/passkeys/${name}`),
			),
		)

		expect(responses.map((response) => response.status())).toEqual([401, 401, 401])
		expect(await responses[0]?.json()).toEqual({
			message: 'You are signed out. Sign in and try again.',
		})

		const crossSite = await page.request.post('/api/passkeys/authentication/options', {
			headers: { Origin: 'https://evil.example' },
		})

		expect(crossSite.status()).toBe(403)
	})

	test('the passkey button is absent with JavaScript turned off, and the password still works', async ({
		browser,
	}) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await page.goto('/login')

		await expect(page.getByRole('button', { name: 'Sign in', exact: true })).toBeVisible()
		await expect(page.getByRole('button', { name: PASSKEY_BUTTON })).toBeHidden()

		await signInWithPassword(page)

		await context.close()
	})

	test('the passkey button is absent in a browser that has no passkeys', async ({ page }) => {
		await page.addInitScript(() => {
			Object.defineProperty(globalThis, 'PublicKeyCredential', { value: undefined })
		})
		await page.goto('/login')

		await expect(page.getByRole('button', { name: 'Sign in', exact: true })).toBeVisible()
		await expect(page.getByRole('button', { name: PASSKEY_BUTTON })).toBeHidden()

		await signInWithPassword(page)
		await page.goto('/settings/account')

		await expect(page.getByText('Adding a passkey needs JavaScript')).toBeVisible()
		await expect(page.getByRole('button', { name: 'Add a passkey' })).toBeHidden()
	})

	test('a passkey is removed without JavaScript, and then signs nobody in', async ({
		page,
		browser,
	}) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const plain = await context.newPage()

		await signInWithPassword(plain)
		await plain.goto('/settings/account')
		await plain.getByRole('button', { name: 'Remove Test key' }).click()

		await expect(plain).toHaveURL('/settings/account')
		await expect(plain.getByText('No passkeys yet.')).toBeVisible()

		await context.close()

		// The authenticator still holds the passkey and still answers with it
		await plugInWithPasskey(page)
		await page.goto('/login?next=%2Fsettings%2Faccount')
		await page.getByRole('button', { name: PASSKEY_BUTTON }).click()

		await expect(page.getByRole('alert')).toHaveText("That passkey can't sign you in.")
		await expect(page).toHaveURL('/login?next=%2Fsettings%2Faccount')

		await page.goto('/')

		await expect(page).toHaveURL('/login')
	})

	test('repeated failed passkey sign-ins from one address have to wait', async ({ page }) => {
		await page.goto('/login')

		const answer = JSON.stringify({
			response: {
				id: 'AAAA',
				rawId: 'AAAA',
				type: 'public-key',
				response: { clientDataJSON: 'e30', authenticatorData: 'AA', signature: 'AA' },
			},
		})

		const malformed = await post(page, '/api/passkeys/authentication/verify', '{"response":{}}')

		expect(malformed.status()).toBe(400)

		const statuses: number[] = []

		for (let count = 0; count < 6; count += 1) {
			// oxlint-disable-next-line eslint/no-await-in-loop -- The attempts must arrive one after another
			const response = await post(page, '/api/passkeys/authentication/verify', answer)

			statuses.push(response.status())
		}

		// The failed sign-in of the test before this one counted too
		expect(statuses).toEqual([401, 401, 401, 401, 429, 429])

		const limited = await post(page, '/api/passkeys/authentication/verify', answer)

		expect(await limited.json()).toEqual({ message: 'Too many attempts. Try again in 15 min.' })

		// The password form counts on its own
		await signInWithPassword(page)
	})
})
