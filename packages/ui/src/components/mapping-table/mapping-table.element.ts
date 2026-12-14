import { describeSummary, review, type Review } from './mapping-table.client'
import {
	approveButtons,
	choiceOf,
	clearError,
	flag,
	formsOf,
	govern,
	markSelect,
	unclaim,
	type Submitter,
} from './mapping-table.marks'
import { unwatchPage, watchPage, type PageTable } from './mapping-table.page'

const SELECT = 'select[data-slot="mapping-table-select"]'

/* What the watcher hears in the table. */
const WATCHED: MutationObserverInit = {
	subtree: true,
	childList: true,
	attributes: true,
	attributeFilter: ['data-proposed', 'data-episodes', 'selected', 'value', 'form', 'type'],
}

/**
 * `<oc-mapping-table>` wraps the server's table of files and the episodes proposed for them, one
 * native `<select>` per file. The table reads and submits as it is. Upgraded, it checks the
 * choices as they change:
 *
 * - a file whose episodes overlap another file's, or whose option lists episodes that cannot be
 *   read, gets `data-conflict` on its row, and `aria-invalid` and a custom validity error on its
 *   select. A conflict also shows, and describes the select with, its note;
 * - a file whose choice differs from the proposal gets `data-dirty` on its row;
 * - the polite live region `[data-slot="mapping-table-summary"]` counts what is mapped, skipped,
 *   in conflict and changed;
 * - the approve buttons are `disabled` while the mapping cannot be approved, as with no file
 *   mapped, or no row at all. They are those named by id in `approve`, or else the submit buttons
 *   of the table's forms, but for one with `formnovalidate`. The table's forms are those of its
 *   selects, and the one its `form` attribute names or else the one around it. A button
 *   disabled before stays disabled, and one that two tables govern waits for both. The table
 *   leaves `aria-disabled` alone: the confirmed action marks a busy button with it;
 * - a submit of those forms is held while the mapping cannot be approved, unless its button has
 *   `formnovalidate`, like one that turns the whole decision down.
 *
 * The reset button (`[data-mapping-reset]`) is hidden until the element upgrades, or until it
 * looks again at one a swap put in, and puts only
 * the table's selects back to what the server proposed. A reset of the whole form is checked
 * after. The host carries `data-dirty` and `data-conflict` for the table as a whole. A script that
 * sets a select's value calls `update()`, as no event fires.
 */
class MappingTableElement extends HTMLElement {
	public static readonly observedAttributes = ['approve', 'form']

	/*
	 * Rows a fetched region adds, proposals it changes, and buttons it puts in the forms are
	 * checked again. The summary's own text is passed over.
	 */
	private readonly watcher = new MutationObserver((records) => {
		const summary = this.summary()

		if (records.some((record) => summary === null || !summary.contains(record.target))) {
			this.update()
		}
	})

	/* The forms the table answered for when it last looked. */
	private forms = new Set<HTMLFormElement>()

	/* What the document's one page watcher asks of this table. */
	private readonly page: PageTable = {
		host: this,
		forms: () => this.forms,
		held: () => this.held,
		update: () => {
			this.update()
		},
	}

	/* The buttons this table holds disabled. */
	private held = new Set<Submitter>()

	/* The selects this table gave a validity error to. */
	private invalidated = new Set<HTMLSelectElement>()

	/* Counts connections, so work queued in one is dropped in the next. */
	private epoch = 0

	private approvable = true

	/* The document the element was connected to, which keeps its listeners and its watcher. */
	private connectedTo: Document | undefined

	public connectedCallback(): void {
		const document = this.ownerDocument

		this.connectedTo = document

		this.epoch += 1
		this.addEventListener('change', this.onChange)
		this.addEventListener('input', this.onChange)
		this.addEventListener('click', this.onClick)
		document.addEventListener('reset', this.onReset)
		// Captured on the document, so it runs before the confirmed action asks about the form
		document.addEventListener('submit', this.onSubmit, { capture: true })
		document.addEventListener('oc-live:updated', this.onSwap)
		this.watcher.observe(this, WATCHED)
		watchPage(document, this.page)
		this.update()
	}

	public disconnectedCallback(): void {
		// Moved to another document, the element already has that one as its owner: what it set up
		// is on the document it was connected to
		const document = this.connectedTo ?? this.ownerDocument

		this.connectedTo = undefined

		this.epoch += 1
		this.removeEventListener('change', this.onChange)
		this.removeEventListener('input', this.onChange)
		this.removeEventListener('click', this.onClick)
		document.removeEventListener('reset', this.onReset)
		document.removeEventListener('submit', this.onSubmit, { capture: true })
		document.removeEventListener('oc-live:updated', this.onSwap)
		this.watcher.disconnect()
		unwatchPage(document, this.page)

		// What a table that is gone set up could never be undone
		for (const button of this.held) {
			unclaim(button, this)
		}

		for (const select of this.invalidated) {
			clearError(select, this)
		}

		this.held = new Set()
		this.forms = new Set()
		this.invalidated = new Set()
		this.approvable = true
	}

	public attributeChangedCallback(): void {
		if (this.isConnected) {
			this.update()
		}
	}

	/** The selects of the table, one per file. */
	public get selects(): HTMLSelectElement[] {
		return [...this.querySelectorAll<HTMLSelectElement>(SELECT)]
	}

	/** Puts every select back to what the server proposed. */
	public reset(): void {
		for (const select of this.selects) {
			const { proposed } = select.dataset

			if (proposed !== undefined && select.value !== proposed) {
				select.value = proposed
			}
		}

		this.update()
	}

	/** Checks the choices as they are now and shows the result. */
	public update(): Review {
		const { selects } = this
		const result = review(selects.map((select) => choiceOf(select)))

		// A select that left the table keeps no error of the table's
		for (const select of this.invalidated) {
			if (!selects.includes(select)) {
				clearError(select, this)
				this.invalidated.delete(select)
			}
		}

		const marking = { host: this, result, invalidated: this.invalidated }

		for (const select of selects) {
			markSelect(select, marking)
		}

		flag(this, 'data-dirty', result.dirty.size > 0)
		flag(this, 'data-conflict', result.conflicts.size > 0 || result.invalid.size > 0)

		const summary = this.summary()
		const text = describeSummary(result.summary)

		if (summary !== null && summary.textContent !== text) {
			summary.textContent = text
		}

		// A swap may have put in the server's reset button, hidden until the element shows it
		for (const button of this.querySelectorAll<HTMLElement>('[data-mapping-reset]')) {
			if (button.hasAttribute('hidden')) {
				button.removeAttribute('hidden')
			}
		}

		const forms = formsOf(this, selects)

		this.forms = forms

		this.held = govern(this, this.held, result.approvable ? [] : approveButtons(this, forms))
		this.approvable = result.approvable

		return result
	}

	private readonly onChange = (event: Event): void => {
		if (event.target instanceof HTMLSelectElement && event.target.matches(SELECT)) {
			this.update()
		}
	}

	private readonly onClick = (event: MouseEvent): void => {
		const button =
			event.target instanceof Element ? event.target.closest('[data-mapping-reset]') : null

		if (button === null || !this.contains(button)) {
			return
		}

		// Only the table goes back, not the rest of the form it may sit in
		event.preventDefault()
		this.reset()
	}

	/* The form resets its fields after the event: the check waits for that. */
	private readonly onReset = (event: Event): void => {
		const { target } = event

		if (event.defaultPrevented || !(target instanceof HTMLFormElement) || !this.owns(target)) {
			return
		}

		const { epoch } = this

		queueMicrotask(() => {
			// The table may have left the page, or the form, in the meantime
			if (this.epoch === epoch && this.isConnected && this.owns(target)) {
				this.update()
			}
		})
	}

	private readonly onSubmit = (event: SubmitEvent): void => {
		const { target, submitter } = event

		if (
			this.approvable ||
			!(target instanceof HTMLFormElement) ||
			!this.owns(target) ||
			submitter?.hasAttribute('formnovalidate') === true
		) {
			return
		}

		// Sent by Enter in a field, or by a button the table does not govern, it is held all the same
		event.preventDefault()
		event.stopImmediatePropagation()
	}

	/* A region fetched again may have put other buttons, or another form, around the table. */
	private readonly onSwap = (): void => {
		this.update()
	}

	private owns(form: HTMLFormElement): boolean {
		return formsOf(this, this.selects).has(form)
	}

	private summary(): HTMLElement | null {
		return this.querySelector<HTMLElement>('[data-slot="mapping-table-summary"]')
	}
}

declare global {
	interface HTMLElementTagNameMap {
		'oc-mapping-table': MappingTableElement
	}
}

if (customElements.get('oc-mapping-table') === undefined) {
	customElements.define('oc-mapping-table', MappingTableElement)
}

export type { MappingTableElement }
