import { expect, test } from '@playwright/test'

import { setUp, signIn } from './account'
import { bearer, makeProposer, oneTapLinks, propose, strictPolicy } from './proposals'

// A server and a database of its own, with the rehearsal playbooks: the first test makes the
// account and the token the rest propose with
test.describe('actions and decisions', () => {
	test.describe.configure({ mode: 'serial' })

	test('a fresh install observes: a proposal is a shadow in the ledger and nothing runs', async ({
		page,
	}) => {
		await setUp(page)
		await makeProposer(page)

		const outcome = await propose(page, {
			playbook: 'rehearse-a1',
			description: 'Rehearse in shadow',
		})

		expect(outcome.result).toBe('shadow')
		await page.goto('/ledger')
		await expect(page.locator('[data-mode]')).toHaveText('Observe')
		const card = page.locator(`[data-action="${outcome.actionId}"]`)
		await expect(card).toHaveAttribute('data-status', 'shadow')
		await expect(card).toContainText('Rehearse in shadow')
		await expect(card.getByRole('button', { name: 'Undo' })).toHaveCount(0)
	})

	test('an admin switches to auto, and an action runs, lands and is undone through the kernel', async ({
		page,
	}) => {
		await signIn(page)
		await page.goto('/ledger')
		await page.getByRole('button', { name: 'Auto', exact: true }).click()

		await expect(page).toHaveURL('/ledger?done=mode')
		await expect(page.locator('[data-mode]')).toHaveText('Auto')

		const outcome = await propose(page, {
			playbook: 'rehearse-a1',
			description: 'Rehearse for real',
		})

		expect(outcome.result).toBe('succeeded')
		await page.goto('/ledger')
		const card = page.locator(`[data-action="${outcome.actionId}"]`)
		await expect(card).toHaveAttribute('data-status', 'succeeded')
		await card.getByRole('button', { name: 'Undo' }).click()

		await expect(page).toHaveURL('/ledger?done=undone')
		await expect(card).toHaveAttribute('data-status', 'undone')
	})

	test('an A3 action waits for a decision, which the admin answers on the page', async ({
		page,
	}) => {
		await signIn(page)

		const outcome = await propose(page, {
			playbook: 'rehearse-a3',
			description: 'Rehearse what only an owner may',
			decision: { title: 'Run the owner rehearsal?' },
		})

		expect(outcome.result).toBe('needs_decision')
		// Only what destroys nothing may be answered from a notification
		expect(await oneTapLinks(page, outcome.decisionId)).toEqual([])
		await page.goto('/decisions')
		const card = page.locator(`[data-decision="${outcome.decisionId}"]`)
		await expect(card).toHaveAttribute('data-decision-status', 'open')
		await expect(card.locator('oc-time')).toHaveCount(1)
		await expect(card).toContainText('“Deny” applies')
		await card.getByRole('button', { name: 'Approve' }).click()

		await expect(page).toHaveURL(`/decisions?answered=${outcome.decisionId}`)
		await expect(page.locator(`[data-answered="${outcome.decisionId}"]`)).toBeVisible()
		await expect(card).toHaveAttribute('data-decision-status', 'answered')
		await page.goto('/ledger')
		await expect(page.locator('[data-status="succeeded"]').first()).toContainText(
			'Rehearse what only an owner may',
		)
	})

	test('a replacement of a library file waits for the owner, and is confirmed in a dialog', async ({
		page,
	}) => {
		await signIn(page)

		const outcome = await propose(page, {
			playbook: 'rehearse-replace',
			description: 'Replace a copy',
			params: { replaces: [{ kind: 'file', name: 'Old copy.mkv', size: 1024 }], recycleBin: true },
		})

		expect(outcome.result).toBe('needs_decision')
		await page.goto('/decisions')
		const card = page.locator(`[data-decision="${outcome.decisionId}"]`)
		await expect(card.locator('[data-preview]')).toContainText('Old copy.mkv')
		await expect(card.locator('[data-preview]')).toContainText('As the app lists it now')
		// No Always rule stands in for the confirmation
		await expect(card.getByText('Always do this')).toHaveCount(0)
		await card.getByRole('button', { name: 'Approve' }).click()
		const dialog = page.getByRole('alertdialog')
		await expect(dialog).toContainText('Old copy.mkv')
		await dialog.getByRole('button', { name: 'Approve' }).click()

		// The region hears the answer on the event stream and moves the card to what was decided
		await expect(card).toHaveAttribute('data-decision-status', 'answered')
	})

	test('a decision nobody answers takes its default at the deadline', async ({ page }) => {
		await signIn(page)

		const outcome = await propose(page, {
			playbook: 'rehearse-a3',
			description: 'Rehearse a missed deadline',
			decision: { title: 'Nobody answers this', deadlineSeconds: 5 },
		})

		await page.goto('/decisions')
		const card = page.locator(`[data-decision="${outcome.decisionId}"]`)
		await expect(card).toHaveAttribute('data-decision-status', 'open')

		await expect
			.poll(
				async () => {
					await page.goto('/decisions')

					return card.evaluate((node) =>
						node instanceof HTMLElement ? node.dataset.decisionStatus : undefined,
					)
				},
				{ timeout: 20_000 },
			)
			.toBe('default_applied')
		await expect(card).toContainText('No answer came: “Deny” applied')
	})

	test('one tap answers a decision that destroys nothing, once', async ({ page }) => {
		await signIn(page)

		const outcome = await propose(page, {
			playbook: 'rehearse-a2',
			description: 'Rehearse a bounded action',
			ask: true,
		})

		// The proposer got no link back; the outbox, the admin's, holds them for a notification
		const links = await oneTapLinks(page, outcome.decisionId)
		const link = links.find((tap) => tap.choice === 'approve')?.path ?? ''

		expect(link).toMatch(/^\/decisions\/one-tap\?token=v1\./u)
		await page.goto(link)
		await expect(page.locator(`[data-one-tap="${outcome.decisionId}"]`)).toContainText(
			'The link answers “Approve”',
		)
		await page.getByRole('button', { name: 'Approve' }).click()
		await expect(page.locator(`[data-answered="${outcome.decisionId}"]`)).toBeVisible()

		await page.goto(link)
		await expect(page.getByRole('alert')).toContainText('This link answers nothing')
	})

	test('safe mode freezes every action until an admin clears it, and a token cannot', async ({
		page,
	}) => {
		await signIn(page)
		await page.goto('/ledger')
		await page.getByLabel('Why freeze every action').fill('Rehearsing a freeze')
		await page.getByRole('button', { name: 'Engage safe mode' }).click()

		await expect(page).toHaveURL('/ledger?done=engaged')
		await expect(page.locator('[data-safe-mode="engaged"]')).toContainText('Rehearsing a freeze')

		const frozen = await propose(page, { playbook: 'rehearse-a1', description: 'Rehearse frozen' })

		const cleared = await page.request.post('/api/v1/core/actions/mode', {
			headers: { Authorization: bearer() },
			data: { op: 'clear_safe_mode' },
		})

		expect(frozen.result).toBe('blocked')
		expect(frozen.guard).toBe('safe_mode')
		expect(cleared.status()).toBe(403)
		await page.goto('/ledger')
		await expect(page.locator('[data-safe-mode="engaged"]')).toBeVisible()
		await page.getByRole('button', { name: 'Clear safe mode' }).click()

		await expect(page).toHaveURL('/ledger?done=cleared')
		await expect(page.locator('[data-safe-mode="clear"]')).toHaveCount(1)
		const thawed = await propose(page, { playbook: 'rehearse-a1', description: 'Rehearse thawed' })

		expect(thawed.result).toBe('succeeded')
	})

	test('a replacement whose transfer goes to a recycle bin runs, and an escalation only tells', async ({
		page,
	}) => {
		await signIn(page)

		const replaced = await propose(page, {
			playbook: 'rehearse-replace',
			description: 'Replace a transfer',
			params: {
				replaces: [{ kind: 'transfer', name: 'Old transfer', size: null }],
				recycleBin: true,
			},
		})

		const told = await propose(page, {
			playbook: 'rehearse-esc',
			description: 'Something only the owner can fix',
		})

		expect(replaced.result).toBe('succeeded')
		expect(told.result).toBe('escalated')
		await page.goto('/decisions')
		const card = page.locator(`[data-decision="${told.decisionId}"]`)
		await expect(card).toHaveAttribute('data-decision-status', 'open')
		await expect(card.getByRole('button', { name: 'Approve' })).toHaveCount(0)
		await expect(card.getByText('Never do this')).toHaveCount(0)
		await card.getByRole('button', { name: 'Got it' }).click()
		await expect(card).toHaveAttribute('data-decision-status', 'answered')
	})

	test('the pages carry a strict policy and work whole with scripts off', async ({ browser }) => {
		const context = await browser.newContext({ javaScriptEnabled: false })
		const page = await context.newPage()

		await signIn(page)

		await strictPolicy(page, '/ledger')
		await strictPolicy(page, '/decisions')

		// Back to observe, as a form
		await page.goto('/ledger')
		await page.getByRole('button', { name: 'Observe', exact: true }).click()
		await expect(page).toHaveURL('/ledger?done=mode')
		await expect(page.locator('[data-mode]')).toHaveText('Observe')
		await page.getByRole('button', { name: 'Assist', exact: true }).click()
		await expect(page.locator('[data-mode]')).toHaveText('Assist')
		await page.getByRole('button', { name: 'Auto', exact: true }).click()
		await expect(page.locator('[data-mode]')).toHaveText('Auto')

		// A destructive answer is asked about again by the page itself
		const outcome = await propose(page, {
			playbook: 'rehearse-replace',
			description: 'Replace without scripts',
			params: { replaces: [{ kind: 'file', name: 'Older copy.mkv', size: null }] },
		})

		await page.goto('/decisions')
		const card = page.locator(`[data-decision="${outcome.decisionId}"]`)
		await card.getByRole('button', { name: 'Approve' }).click()
		const asking = page.locator(`[data-confirming="${outcome.decisionId}"]`)
		await expect(asking).toContainText('Older copy.mkv')
		await asking.getByRole('button', { name: 'Approve' }).click()

		await expect(page).toHaveURL(`/decisions?answered=${outcome.decisionId}`)
		await expect(card).toHaveAttribute('data-decision-status', 'answered')

		// The proposer can't answer what it proposed: the token has no `approve`, and a script
		// that had it would still be the proposer
		const own = await page.request.post(`/api/v1/core/decisions/${outcome.decisionId}/answer`, {
			headers: { Authorization: bearer() },
			data: { choice: 'deny' },
		})

		expect(own.status()).toBe(403)
		await context.close()
	})
})
