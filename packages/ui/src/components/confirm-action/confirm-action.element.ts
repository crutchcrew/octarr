import type { UiAlertDialogElement } from '@ui-sdk/web/alert-dialog'
import { toast } from '@ui-sdk/web/toast'

import {
	isSameDocument,
	operationOf,
	submitConfirmed,
	type Operation,
} from './confirm-action.client'

/* The question the dialog is asking, until it is answered or taken back. */
interface Question {
	dialog: UiAlertDialogElement
	watcher: MutationObserver
}

/* The form the question is about, and the button that asked it. */
interface Asked {
	host: HTMLElement
	form: HTMLFormElement
	button: HTMLElement | null
	submitter: HTMLElement | null
	/* What the form said as the dialog opened: this is what gets sent. */
	operation: Operation
}

/*
 * Whether the form would now send something else than the dialog asks about. A form that a swap
 * took off the page, or put another in place of, is no longer the one the reader sees.
 */
function isChanged(asked: Asked): boolean {
	const { host, form } = asked

	return (
		!form.isConnected ||
		host.querySelector('form') !== form ||
		operationOf(form, asked.submitter)?.key !== asked.operation.key
	)
}

/* Says a success in a toast, if there is anything to say, and hands back what it said. */
function report(message: string | null): string | undefined {
	if (message === null || message === '') {
		return undefined
	}

	toast.success(message)

	return message
}

/**
 * `<oc-confirm-action>` wraps a form whose action cannot be undone, and the alert dialog that asks
 * about it. The form works as it is: its post tells the server that nobody was asked, and the
 * server answers with a page that asks. Upgraded, the button opens the dialog instead. Only the
 * dialog's confirming answer sends the form, once, with `fetch` and the confirmation set.
 *
 * What is sent is what the reader was asked about: the address and the fields are taken as the
 * dialog opens. If the form changes under the open dialog, as when a region around it is fetched
 * again, or leaves the page, the dialog closes and nothing is sent. The same operation is not
 * sent twice while it is on its way, from this form or from a copy of it.
 *
 * Two things are the server's and not this element's. It has to answer a post that carries
 * `confirmed=false` with the page that asks, and never act on it. And it decides what a second
 * post of the same action does when the answer to the first was lost on the way: nothing here
 * makes an action safe to repeat.
 *
 * - `variant`: `danger` for an action that destroys something. The wrapper styles by it.
 * - `success-message`, `error-message`: what the toast says when the server sends no message.
 * - `data-pending`: present from the reader's agreement until the server answered.
 * - `oc-confirm-action:done`: bubbles after a success that sends the browser nowhere, so a region
 *   around it fetches its content again. `detail.message` is what the toast said.
 */
class ConfirmActionElement extends HTMLElement {
	private question: Question | undefined

	/* The form is on its way to the server: a second submit starts nothing. */
	private sending = false

	public connectedCallback(): void {
		this.addEventListener('submit', this.onSubmit)
	}

	public disconnectedCallback(): void {
		this.removeEventListener('submit', this.onSubmit)
		this.withdraw()
	}

	private readonly onSubmit = (event: SubmitEvent): void => {
		const form = event.target
		const dialog = this.querySelector<UiAlertDialogElement>('ui-alert-dialog')

		// Without a dialog that can ask yet, or with a form that does not post, the browser sends
		// the form itself and the server asks
		if (
			!(form instanceof HTMLFormElement) ||
			form.method !== 'post' ||
			dialog === null ||
			customElements.get(dialog.localName) === undefined
		) {
			return
		}

		const button = event.submitter ?? form.querySelector<HTMLElement>('[type="submit"]')
		const operation = operationOf(form, event.submitter)

		// The same goes for a form that leaves this origin, which is never fetched
		if (operation === undefined) {
			return
		}

		event.preventDefault()

		if (this.question !== undefined || this.sending) {
			return
		}

		// Whatever goes wrong on the way, the button is not left waiting for good
		this.ask({ host: this, form, button, submitter: event.submitter, operation }, dialog).catch(
			() => {
				this.withdraw()
				this.release(button)
			},
		)
	}

	/* Takes the question back: the dialog closes, and its answer is no longer acted on. */
	private withdraw(): void {
		const { question } = this

		this.question = undefined
		question?.watcher.disconnect()

		if (question !== undefined) {
			question.dialog.open = false
		}
	}

	private async ask(asked: Asked, dialog: UiAlertDialogElement): Promise<void> {
		const { button, operation } = asked

		const question: Question = {
			dialog,
			watcher: new MutationObserver(() => {
				if (this.question === question && isChanged(asked)) {
					this.withdraw()
				}
			}),
		}

		this.question = question
		question.watcher.observe(asked.form, {
			subtree: true,
			childList: true,
			attributes: true,
			characterData: true,
		})
		// A swap that puts another form in this one's place changes nothing inside the old one
		question.watcher.observe(this, { subtree: true, childList: true })

		const answer = await dialog.api.open()

		if (this.question !== question) {
			return
		}

		this.question = undefined
		question.watcher.disconnect()
		// The dialog was opened by no trigger, so it has none to give the focus back to
		button?.focus()

		// A field a script set leaves no trace for the observer: the form is read once more
		if (answer.returnValue !== 'confirm' || isChanged(asked)) {
			return
		}

		this.explain('')
		this.sending = true
		this.setPending(button, true)

		const outcome = await submitConfirmed(operation)

		if (outcome?.ok === true) {
			const message = report(outcome.message ?? this.getAttribute('success-message'))

			if (outcome.redirect !== undefined) {
				location.assign(outcome.redirect)

				// On the way to another page the button stays busy: nothing here can be sent
				// again. Within this document the page stays, and so does the form
				if (!isSameDocument(outcome.redirect)) {
					return
				}
			}

			this.release(button)
			this.dispatchEvent(
				new CustomEvent('oc-confirm-action:done', { bubbles: true, detail: { message } }),
			)

			return
		}

		this.release(button)

		if (outcome !== undefined) {
			this.fail(outcome.message ?? this.getAttribute('error-message') ?? 'The action failed.')
		}
	}

	private fail(message: string): void {
		this.explain(message)
		toast.error(message)
	}

	/* A toast is gone in seconds: the reason stays next to the button it belongs to. */
	private explain(message: string): void {
		const error = this.querySelector<HTMLElement>('[data-confirm-error]')

		if (error !== null) {
			error.hidden = message === ''
			error.textContent = message
		}
	}

	/* The server answered: the button can be pressed again. */
	private release(button: HTMLElement | null): void {
		this.setPending(button, false)
		this.sending = false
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
