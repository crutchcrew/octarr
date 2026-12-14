/*
 * One observer per document for every mapping table on it. A submit button can belong to a form
 * from outside it, by its `form` attribute, and a form or a named button can come and go
 * anywhere, so the whole page is watched: but only for buttons, inputs and forms, and each change
 * goes only to the tables it can concern.
 */

/** What a table answers for, as the page watcher asks about it. */
export interface PageTable {
	readonly host: HTMLElement
	/* The forms the table answered for when it last looked. */
	forms: () => ReadonlySet<HTMLFormElement>
	/* The buttons it holds disabled. */
	held: () => ReadonlySet<Element>
	update: () => void
}

/* Every input, whatever its type now: one that was a submit button may have stopped being one. */
const WATCHED = 'form, button, input'

const OPTIONS: MutationObserverInit = {
	subtree: true,
	childList: true,
	attributes: true,
	attributeOldValue: true,
	attributeFilter: ['form', 'type', 'formnovalidate', 'id'],
}

interface Page {
	observer: MutationObserver
	tables: Set<PageTable>
}

const pages = new WeakMap<Document, Page>()

/* The buttons, inputs and forms a change touched. */
function touched(record: MutationRecord): Element[] {
	if (record.type === 'attributes') {
		return record.target instanceof Element && record.target.matches(WATCHED) ? [record.target] : []
	}

	const elements: Element[] = []

	for (const node of [...record.addedNodes, ...record.removedNodes]) {
		if (node instanceof Element) {
			if (node.matches(WATCHED)) {
				elements.push(node)
			}

			elements.push(...node.querySelectorAll(WATCHED))
		}
	}

	return elements
}

function words(value: string | null): Set<string> {
	return new Set((value ?? '').split(/\s+/u).filter((word) => word !== ''))
}

/* The form a control belongs to now, for the controls that have one. */
function formOf(element: Element): HTMLFormElement | null {
	return element instanceof HTMLButtonElement || element instanceof HTMLInputElement
		? element.form
		: null
}

/** Whether a change to these elements may change what the table holds or answers for. */
export function concerns(table: PageTable, elements: Element[], record: MutationRecord): boolean {
	const { host } = table
	const forms = table.forms()
	const held = table.held()

	// The ids the table's forms have, or that its own `form` and its selects' name, though no
	// such form is on the page yet: one may come later. An id is a whole string, never split
	const formIds = new Set(
		[
			...[...forms].map((form) => form.id),
			host.getAttribute('form'),
			...[...host.querySelectorAll('select[form]')].map((select) => select.getAttribute('form')),
		].filter((id) => id !== null && id !== ''),
	)

	const named = words(host.getAttribute('approve'))
	const old = record.type === 'attributes' ? record.oldValue : null
	const oldId = record.attributeName === 'id' ? old : null
	const oldForm = record.attributeName === 'form' ? old : null

	return elements.some((element) => {
		if (held.has(element) || named.has(element.id) || (oldId !== null && named.has(oldId))) {
			return true
		}

		if (element instanceof HTMLFormElement) {
			return (
				forms.has(element) ||
				formIds.has(element.id) ||
				(oldId !== null && formIds.has(oldId)) ||
				element.contains(host)
			)
		}

		const form = formOf(element)

		return (
			(form !== null && forms.has(form)) ||
			formIds.has(element.getAttribute('form') ?? '') ||
			(oldForm !== null && formIds.has(oldForm))
		)
	})
}

function deliver(page: Page, records: MutationRecord[]): void {
	const changes = records.map((record) => ({ record, elements: touched(record) }))

	for (const table of page.tables) {
		if (
			changes.some(
				({ record, elements }) => elements.length > 0 && concerns(table, elements, record),
			)
		) {
			table.update()
		}
	}
}

/** Starts telling the table about the page's buttons and forms. */
export function watchPage(document: Document, table: PageTable): void {
	let page = pages.get(document)

	if (page === undefined) {
		const tables = new Set<PageTable>()

		const observer = new MutationObserver((records) => {
			const current = pages.get(document)

			if (current !== undefined) {
				deliver(current, records)
			}
		})

		page = { observer, tables }
		pages.set(document, page)
		observer.observe(document, OPTIONS)
	}

	page.tables.add(table)
}

/** Stops telling the table. The observer goes with the document's last table. */
export function unwatchPage(document: Document, table: PageTable): void {
	const page = pages.get(document)

	if (page === undefined || !page.tables.delete(table) || page.tables.size > 0) {
		return
	}

	page.observer.disconnect()
	pages.delete(document)
}
