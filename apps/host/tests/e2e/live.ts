import type { Page } from '@playwright/test'

/** Waits until the page took in its next update. */
export async function updated(page: Page): Promise<void> {
	await page.evaluate(
		async () =>
			new Promise<void>((resolve) => {
				document.addEventListener(
					'oc-live:updated',
					() => {
						resolve()
					},
					{ once: true },
				)
			}),
	)
}
