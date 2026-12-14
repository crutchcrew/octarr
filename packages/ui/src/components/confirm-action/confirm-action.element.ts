import type { UiAlertDialogElement } from '@ui-sdk/web/alert-dialog'
import { toast } from '@ui-sdk/web/toast'

import { actionOf, submitConfirmed } from './confirm-action.client'

/**
 * `<oc-confirm-action>` wraps a form whose action cannot be undone, and the alert dialog that asks
 * about it. The form works as it is: its post tells the server that nobody was asked, and the
 * server answers with a page that asks. Upgraded, the button opens the dialog instead. Only the
 * dialog's confirming answer sends the form, once, with `fetch` and the confirmation set.
 *
 * - `variant`: `danger` for an action that destroys something. The wrapper styles by it.
 * - `success-message`, `error-message`: what the toast says when the server sends no message.
 * - `data-pending`: present from the reader's agreement until the server answered.
 * - `oc-confirm-action:done`: bubbles after a success that sends the browser nowhere, so a region
 *   around it fetches its content again. `detail.message` is what the toast said.
 */
class ConfirmActionElement extends HTMLElement {
	/* The dialog is open, or the form is on its way: a second submit starts nothing. */
	private busy = false

	public connectedCallback(): void {
		this.addEventListener('submit', this.onSubmit)
	}

	public disconnectedCallback(): void {
		this.removeEventListener('submit', this.onSubmit)
	}

	private readonly onSubmit = (event: SubmitEvent): void => {
		const form = event.target
		const dialog = this.querySelector<UiAlertDialogElement>('ui-alert-dialog')

		// Without a dialog that can ask yet, or with a form that leaves this origin or does not
		// post, the browser sends the form itself and the server asks
		if (
			!(form instanceof HTMLFormElement) ||
			form.method !== 'post' ||
			actionOf(form) === undefined ||
			dialog === null ||
			customElements.get(dialog.localName) === undefined
		) {
			return
		}

		event.preventDefault()

		if (this.busy) {
			return
		}

		const button = event.submitter ?? form.querySelector<HTMLElement>('[type="submit"]')

		this.busy = true
		// Whatever goes wrong on the way, the button is not left waiting for good
		this.run(form, button, dialog).catch(() => {
			this.setPending(button, false)
			this.busy = false
		})
	}

	private async run(
		form: HTMLFormElement,
		button: HTMLElement | null,
		dialog: UiAlertDialogElement,
	): Promise<void> {
		const answer = await dialog.api.open()

		// The dialog was opened by no trigger, so it has none to give the focus back to
		button?.focus()

		if (answer.returnValue !== 'confirm') {
			this.busy = false

			return
		}

		this.setPending(button, true)

		const outcome = await submitConfirmed(form, button)

		if (!outcome.ok) {
			toast.error(outcome.message ?? this.getAttribute('error-message') ?? 'The action failed.')
			this.setPending(button, false)
			this.busy = false

			return
		}

		const message = outcome.message ?? this.getAttribute('success-message') ?? undefined

		if (message !== undefined && message !== '') {
			toast.success(message)
		}

		// On the way to another page the button stays busy: nothing here can be sent again
		if (outcome.redirect !== undefined) {
			location.assign(outcome.redirect)

			return
		}

		this.setPending(button, false)
		this.busy = false
		this.dispatchEvent(
			new CustomEvent('oc-confirm-action:done', { bubbles: true, detail: { message } }),
		)
	}

	/* The button stays focusable while it waits, so the focus is not thrown to the page. */
	private setPending(button: HTMLElement | null, pending: boolean): void {
		this.toggleAttribute('data-pending', pending)

		if (pending) {
			button?.setAttribute('aria-busy', 'true')
			button?.setAttribute('aria-disabled', 'true')
		} else {
			button?.removeAttribute('aria-busy')
			button?.removeAttribute('aria-disabled')
		}
	}
}

declare global {
	interface HTMLElementTagNameMap {
		'oc-confirm-action': ConfirmActionElement
	}
}

if (customElements.get('oc-confirm-action') === undefined) {
	customElements.define('oc-confirm-action', ConfirmActionElement)
}
