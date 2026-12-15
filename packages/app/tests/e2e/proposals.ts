import { expect, type Page } from '@playwright/test'
import * as v from 'valibot'

/** The token the suite proposes with: a script, so the signed-in admin is someone else. */
let token = ''

/** What `Authorization` carries to sign a request in as that token. */
export function bearer(): string {
	return `Bearer ${token}`
}

let made = 0

/** A target of its own for every proposal, so no two of them meet in the attempt cap. */
function target() {
	made += 1

	return { kind: 'item', id: `item-${made}` }
}

const OneTapLink = v.object({ choice: v.string(), path: v.string() })

const Outcome = v.object({
	result: v.string(),
	actionId: v.nullable(v.string()),
	decisionId: v.nullable(v.string()),
	guard: v.nullable(v.string()),
})

const OneTapLinks = v.array(OneTapLink)

const Notification = v.object({ decisionId: v.string(), kind: v.string(), links: OneTapLinks })

const Outbox = v.object({ notifications: v.array(Notification) })

const Proposed = v.object({ outcomes: v.tuple([Outcome]) })

/** One proposal, as the API takes it, apart from its target. */
interface Item {
	playbook: string
	description: string
	ask?: boolean
	/**
	 * What the rehearsal's pretend app holds: for `rehearse-replace`, what it would replace. The
	 * kernel reads it from the playbook, never from what a proposer says it replaces.
	 */
	params?: {
		replaces?: { kind: string; name: string; size: number | null }[]
		recycleBin?: boolean
	}
	decision?: { title: string; deadlineSeconds?: number }
}

/** Proposes one action of a rehearsal playbook as the token, and says what became of it. */
export async function propose(page: Page, item: Item): Promise<v.InferOutput<typeof Outcome>> {
	const response = await page.request.post('/api/v1/core/actions', {
		headers: { Authorization: bearer() },
		data: { service: 'core', items: [{ target: target(), ...item }] },
	})

	expect(response.status()).toBe(200)

	const [outcome] = v.parse(Proposed, await response.json()).outcomes

	return outcome
}

/**
 * The one-tap links the notification outbox holds for `decision`, as the signed-in admin reads
 * them: a proposer is never handed one.
 */
export async function oneTapLinks(
	page: Page,
	decision: string | null,
): Promise<v.InferOutput<typeof OneTapLink>[]> {
	const response = await page.request.get('/api/v1/core/decisions/notifications')

	expect(response.status()).toBe(200)

	return v
		.parse(Outbox, await response.json())
		.notifications.filter(
			(notification) => notification.decisionId === decision && notification.kind === 'created',
		)
		.flatMap((notification) => notification.links)
}

/** Opens `path` and checks it came with a policy that allows only scripts with its nonce. */
export async function strictPolicy(page: Page, path: string): Promise<void> {
	const response = await page.goto(path)
	const policy = (await response?.headerValue('content-security-policy')) ?? ''

	expect(response?.status()).toBe(200)
	expect(policy).toMatch(/script-src 'self' 'nonce-[\w+/=-]+';/u)
	expect(policy).not.toContain('unsafe-inline')
}

/** Makes the token on the tokens page, with every scope but `approve`. */
export async function makeProposer(page: Page): Promise<void> {
	await page.goto('/account/tokens')
	await page.getByLabel('Name').fill('proposer')
	await page.getByRole('checkbox', { name: 'act:a2' }).check()
	await page.getByRole('button', { name: 'Create token' }).click()

	token = await page.getByLabel('New token').inputValue()
}
