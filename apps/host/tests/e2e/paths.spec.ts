import { Buffer } from 'node:buffer'
import { connect } from 'node:net'

import { expect, test } from '@playwright/test'

import { SETUP_CODE } from '../../playwright.config'

/**
 * Sends a `GET` for `target` as the bytes given and reads the whole answer. A browser or an HTTP
 * client would tidy the path before it left: `/_astro/../` goes out as `/`.
 */
async function rawGet(origin: string, target: string, cookie: string): Promise<string> {
	const { host, port } = new URL(origin)
	const lines = [`GET ${target} HTTP/1.1`, `Host: ${host}`, 'Connection: close']

	if (cookie !== '') {
		lines.push(`Cookie: ${cookie}`)
	}

	return new Promise<string>((resolve, reject) => {
		const chunks: Buffer[] = []

		const socket = connect(Number(port), '127.0.0.1', () => {
			socket.write(`${lines.join('\r\n')}\r\n\r\n`)
		})

		socket.on('data', (chunk: Buffer) => {
			chunks.push(chunk)
		})
		socket.on('end', () => {
			resolve(Buffer.concat(chunks).toString('utf8'))
		})
		socket.on('error', reject)
	})
}

// A server and a database of its own for the file: the first test makes the account
test.describe('paths', () => {
	test.describe.configure({ mode: 'serial' })

	test('a path written to read as another page is refused, signed out and signed in', async ({
		page,
	}) => {
		await page.goto('/setup')
		await page.getByLabel('Setup code').fill(SETUP_CODE)
		await page.getByLabel('Username', { exact: true }).fill('alex')
		await page.getByLabel('Password', { exact: true }).fill('correct horse battery')
		await page.getByRole('button', { name: 'Create account' }).click()

		await expect(page).toHaveURL('/')

		const { origin } = new URL(page.url())
		const cookies = await page.context().cookies()
		const session = cookies.map(({ name, value }) => `${name}=${value}`).join('; ')

		// To the engine these are built assets, which anyone may have and a cache may keep. To the
		// app, which resolves the dot segment, they are the home page and the account page.
		const targets = [
			'/_astro/../',
			'/_astro/%2e%2e/',
			'/_astro/.%2E/',
			'/_astro/../settings/account',
			'/_astro/%2e%2e/settings/account',
			'/_astro/%2E%2E/settings/account',
		]

		const asked = targets.flatMap((target) => [
			{ target, cookie: '' },
			{ target, cookie: session },
		])

		const plain = await rawGet(origin, '/', session)

		const answers = await Promise.all(
			asked.map(async ({ target, cookie }) => rawGet(origin, target, cookie)),
		)

		// Asked for plainly, the page is there, for this visitor only
		expect(plain).toContain('HTTP/1.1 200 OK')
		expect(plain.toLowerCase()).toContain('cache-control: private, no-store')
		expect(plain).toContain('<title>Home · octarr</title>')

		for (const [index, answer] of answers.entries()) {
			const { target, cookie } = asked[index] ?? { target: '', cookie: '' }
			const sent = `${target} ${cookie === '' ? 'signed out' : 'signed in'}`

			expect(answer, sent).toContain('HTTP/1.1 400 Bad Request')
			expect(answer.toLowerCase(), sent).toContain('cache-control: private, no-store')
			expect(answer, sent).not.toContain('<title>')
			expect(answer.endsWith('\r\n\r\nBad request\n'), sent).toBe(true)
		}
	})

	test('a path whose escapes spell no text is refused before it is an asset or a page', async ({
		page,
	}) => {
		await page.goto('/login')

		const { origin } = new URL(page.url())

		// An overlong dot, a byte no character starts with, and a sequence cut short: under the
		// assets, which pass signed out, and under a page, which sends a visitor to sign in
		const targets = ['/_astro/%C0%AE%C0%AE/', '/_astro/main%FF.css', '/settings/%C3']

		const answers = await Promise.all(targets.map(async (target) => rawGet(origin, target, '')))

		for (const [index, answer] of answers.entries()) {
			const target = targets[index] ?? ''

			expect(answer, target).toContain('HTTP/1.1 400 Bad Request')
			expect(answer.toLowerCase(), target).toContain('cache-control: private, no-store')
			expect(answer.endsWith('\r\n\r\nBad request\n'), target).toBe(true)
		}
	})

	test('a built asset is still there for a visitor who is not signed in', async ({ page }) => {
		await page.goto('/login')

		const { origin } = new URL(page.url())
		const stylesheet = await page.locator('link[rel="stylesheet"]').first().getAttribute('href')

		expect(stylesheet?.startsWith('/_astro/')).toBe(true)

		const answer = await rawGet(origin, stylesheet ?? '', '')

		expect(answer).toContain('HTTP/1.1 200 OK')
		expect(answer.toLowerCase()).toContain('cache-control: public, max-age=31536000, immutable')
	})
})
