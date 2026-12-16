import { type APIResponse, expect, type Page, test } from '@playwright/test'
import * as v from 'valibot'

import { setUp, signIn } from './account'

const Rehearsed = v.object({ reviewId: v.string() })

/** What the spec writes: a mode, or the rehearsal's pack. */
type Sent =
	| { op: 'set_mode'; mode: 'auto' }
	| { op: 'set_playbook_mode'; service: string; playbook: string; mode: 'auto' }
	| { variant: number }

/**
 * Writes as the signed-in admin, from the page's own origin as a form of octarr's would: the
 * engine refuses a write that came from anywhere else.
 */
async function write(page: Page, path: string, data: Sent): Promise<APIResponse> {
	const { origin } = new URL(page.url())
	const response = await page.request.post(path, { headers: { Origin: origin }, data })

	expect(response.status()).toBe(200)

	return response
}

/** Lets the reviewed import ask: the import playbooks start in observe, which only records. */
async function letImportsAsk(page: Page): Promise<void> {
	await write(page, '/api/v1/core/actions/mode', { op: 'set_mode', mode: 'auto' })
	await write(page, '/api/v1/core/actions/mode', {
		op: 'set_playbook_mode',
		service: 'healer',
		playbook: 'import-reviewed',
		mode: 'auto',
	})
}

/**
 * Puts the rehearsal's arr back to a pack of four files whose names say nothing of their
 * episodes, and has the healer map it as a pass would. Each variant is a pack of its own.
 */
async function rehearse(page: Page, variant: number): Promise<string> {
	const response = await write(page, '/api/v1/healer/mapping/rehearse', { variant })

	return v.parse(Rehearsed, await response.json()).reviewId
}

/** Collects the policy violations and console errors of `page` from its first document on. */
async function watch(page: Page): Promise<string[]> {
	const problems: string[] = []

	await page.addInitScript(() => {
		document.addEventListener('securitypolicyviolation', (event) => {
			// oxlint-disable-next-line no-console -- The console is where the test hears of it
			console.error(`policy: ${event.violatedDirective} blocked ${event.blockedURI}`)
		})
	})
	page.on('console', (message) => {
		if (message.type() === 'error') {
			problems.push(message.text())
		}
	})
	page.on('pageerror', (error) => {
		problems.push(`page: ${error.message}`)
	})

	return problems
}

// A server of its own whose healer imports into the rehearsal's arr, in memory, in place of the
// configured ones: the mapping page and the decision it answers run as they would for an arr
test.describe('healer mapping', () => {
	test.describe.configure({ mode: 'serial' })

	test('a titleless pack waits on its review page, which blocks a conflict and imports what was approved', async ({
		page,
	}) => {
		const problems = await watch(page)

		await setUp(page)
		await letImportsAsk(page)

		const review = await rehearse(page, 0)

		// The inbox links the decision to its review page, and offers no approval of its own
		await page.goto('/decisions')
		const card = page.locator('[data-decision]', { hasText: 'Review how the files map' })
		await expect(card.getByRole('button', { name: 'Approve' })).toHaveCount(0)
		await card.locator('[data-mapping-link]').click()
		await expect(page).toHaveURL(`/healer/mapping/${review}`)

		const approve = page.getByRole('button', { name: 'Approve and import' })
		const amber = page.getByLabel('Episode for amber.mkv')
		const cobalt = page.getByLabel('Episode for cobalt.mkv')
		const proposed = await cobalt.inputValue()

		// Two files on one episode: both rows are marked and the mapping can't be approved
		await cobalt.selectOption(await amber.inputValue())
		await expect(cobalt).toHaveAttribute('aria-invalid', 'true')
		await expect(amber).toHaveAttribute('aria-invalid', 'true')
		await expect(page.getByText('Another file is mapped to this episode.').first()).toBeVisible()
		await expect(approve).toBeDisabled()

		// From the keyboard alone: back to the proposal, and the conflict is gone
		await cobalt.focus()
		await cobalt.selectOption(proposed)
		await expect(cobalt).not.toHaveAttribute('aria-invalid', 'true')
		await expect(approve).toBeEnabled()
		await approve.focus()
		await page.keyboard.press('Enter')

		await expect(page.locator('[data-mapping-done]')).toBeVisible()
		await expect(page.locator(`[data-review="${review}"]`)).toHaveAttribute(
			'data-review-status',
			'approved',
		)

		// The kernel ran the import the decision prepared, and the ledger says it landed
		await page.goto('/ledger')
		const imported = page.locator('[data-action]', { hasText: 'import-reviewed' })
		await expect(imported.first()).toHaveAttribute('data-status', 'succeeded')
		expect(problems).toEqual([])
	})

	test('without scripts the form posts as it is, and the engine refuses a conflict', async ({
		browser,
	}) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await signIn(page)
		const review = await rehearse(page, 1)
		await page.goto(`/healer/mapping/${review}`)

		const amber = page.getByLabel('Episode for amber.mkv')
		const cobalt = page.getByLabel('Episode for cobalt.mkv')
		const approve = page.getByRole('button', { name: 'Approve and import' })
		const proposed = await cobalt.inputValue()

		await cobalt.selectOption(await amber.inputValue())
		// Nothing disables the button without a script: the server checks the mapping
		await approve.click()

		await expect(page.locator('[data-mapping-problems]')).toContainText('cobalt.mkv')
		// The page shows the choices it was sent, marked as the conflict they are
		await expect(cobalt).toHaveAttribute('aria-invalid', 'true')

		await page.getByLabel('Episode for cobalt.mkv').selectOption(proposed)
		await page.getByRole('button', { name: 'Approve and import' }).click()

		await expect(page.locator('[data-mapping-done]')).toBeVisible()
		await expect(page.locator(`[data-review="${review}"]`)).toHaveAttribute(
			'data-review-status',
			'approved',
		)
		await context.close()
	})
})
