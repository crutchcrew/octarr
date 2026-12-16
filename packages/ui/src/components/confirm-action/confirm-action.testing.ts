import { mock } from 'bun:test'

import './confirm-action.element'

/** How the dialog was closed: the part of the SDK's answer the element reads. */
export interface Answer {
	returnValue?: string
}

/**
 * A stand-in for the SDK's alert dialog. The registry keeps a definition for good, so the element
 * is defined once, and each test tells its own dialog what to answer.
 */
export class FakeAlertDialog extends HTMLElement {
	/* The element closes its dialog by this property, as the SDK's is closed. */
	public open = false

	public api = { open: mock(async (): Promise<Answer> => ({})) }
}

if (customElements.get('ui-alert-dialog') === undefined) {
	customElements.define('ui-alert-dialog', FakeAlertDialog)
}

interface Mounted {
	host: HTMLElementTagNameMap['oc-confirm-action']
	form: HTMLFormElement
	button: HTMLButtonElement
	dialog: FakeAlertDialog
}

/** Puts the markup the wrapper renders on the page: a whole form, and the dialog next to it. */
export function mountAction(): Mounted {
	const host = document.createElement('oc-confirm-action')

	host.setAttribute('success-message', 'Removed')
	host.setAttribute('error-message', 'The action failed.')
	host.innerHTML = `
		<form method="post" action="/downloads/remove">
			<input type="hidden" name="confirmed" value="false">
			<input type="hidden" name="download" value="dune">
			<button type="submit">Remove</button>
		</form>
		<ui-alert-dialog></ui-alert-dialog>
	`
	document.body.append(host)

	const form = host.querySelector('form')
	const button = host.querySelector('button')
	const dialog = host.querySelector('ui-alert-dialog')

	if (form === null || button === null || !(dialog instanceof FakeAlertDialog)) {
		throw new Error('The markup lost a part')
	}

	return { host, form, button, dialog }
}

/** A dialog that stays open: its answer never comes. */
export async function unanswered(): Promise<Answer> {
	return Promise.withResolvers<Answer>().promise
}

/** Lets the dialog's answer and the server's run through, with no timer another spec may fake. */
export async function settle(): Promise<void> {
	return new Promise((resolve) => {
		globalThis.setImmediate(resolve)
	})
}

/** The fields a `fetch` was called with, as the server would read them. */
export function fieldsOf(init: RequestInit | undefined): Record<string, string> {
	return init?.body instanceof URLSearchParams ? Object.fromEntries(init.body) : {}
}

/** Puts a file the reader chose into a file input, as the browser does. */
export function choose(input: HTMLInputElement | null, file: File): void {
	const transfer = new DataTransfer()

	transfer.items.add(file)

	if (input) {
		input.files = transfer.files
	}
}

/** A form that sends a file, with the file input it needs. */
export function withFileInput(form: HTMLFormElement): HTMLInputElement | null {
	form.enctype = 'multipart/form-data'
	form.insertAdjacentHTML('afterbegin', '<input type="file" name="cover">')

	return form.querySelector('input[type="file"]')
}
