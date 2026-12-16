/*
 * What the mapping table writes on elements it does not own outright: the approve buttons it
 * holds disabled, and the attributes it keeps in step on its rows and selects.
 */

import { episodesOf, type Choice, type Review } from './mapping-table.client'

/* A button that sends the form: a `<button>` or an `<input>` of type submit. */
export type Submitter = HTMLButtonElement | HTMLInputElement

/* The tables holding a button disabled, and whether it was disabled before the first of them. */
interface Claim {
	before: boolean
	tables: Set<HTMLElement>
}

/*
 * One record per button for every table on the page. A button two tables govern stays disabled
 * until both let go, and one that was disabled before any table took it, by the server or another
 * component, stays disabled after.
 */
const claims = new WeakMap<Submitter, Claim>()

export function isSubmitter(element: Element | null): element is Submitter {
	return (
		(element instanceof HTMLButtonElement || element instanceof HTMLInputElement) &&
		element.type === 'submit'
	)
}

export function claim(button: Submitter, table: HTMLElement): void {
	const held = claims.get(button)

	if (held === undefined) {
		claims.set(button, { before: button.disabled, tables: new Set([table]) })
	} else {
		held.tables.add(table)
	}

	if (!button.disabled) {
		button.disabled = true
	}
}

export function unclaim(button: Submitter, table: HTMLElement): void {
	const held = claims.get(button)

	if (held === undefined || !held.tables.delete(table) || held.tables.size > 0) {
		return
	}

	claims.delete(button)
	button.disabled = held.before
}

/* Adds the id of a description to a control's `aria-describedby`, or takes it away. */
export function describeBy(control: Element, id: string, present: boolean): void {
	const ids = (control.getAttribute('aria-describedby') ?? '')
		.split(/\s+/u)
		.filter((item) => item !== '')

	if (ids.includes(id) === present) {
		return
	}

	const next = present ? [...ids, id] : ids.filter((item) => item !== id)

	if (next.length === 0) {
		control.removeAttribute('aria-describedby')
	} else {
		control.setAttribute('aria-describedby', next.join(' '))
	}
}

/* Sets a boolean data attribute only when it changes, so the observer has nothing to hear. */
export function flag(element: Element, name: string, on: boolean): void {
	if (element.hasAttribute(name) !== on) {
		element.toggleAttribute(name, on)
	}
}

/* The message a browser's own validation shows for a file that shares an episode. */
const CONFLICT_MESSAGE = 'Another file is mapped to this episode.'

/* The message for an option whose list of episodes cannot be read. */
const INVALID_MESSAGE = 'This option lists no episode that can be read.'

/* What a select says now, and what the server proposed for it. */
export function choiceOf(select: HTMLSelectElement): Choice {
	// A select with no option at all has none selected, and an index of -1
	const option = select.options.item(select.selectedIndex)
	const { value } = select

	return {
		id: select.dataset.row ?? select.name,
		value,
		proposed: select.dataset.proposed ?? value,
		// An attribute that is there but empty is not one that is missing
		episodes: episodesOf(value, option?.dataset.episodes),
	}
}

/**
 * The forms the table answers for: those of its selects, and its own, which holds even with no row
 * at all. Its own is the one its `form` attribute names, or else the form around it; an empty
 * `form` names none.
 */
export function formsOf(host: HTMLElement, selects: HTMLSelectElement[]): Set<HTMLFormElement> {
	const forms = new Set(selects.flatMap((select) => (select.form === null ? [] : [select.form])))
	const named = host.getAttribute('form')

	// An empty `form` ties the table to no form at all, as it does a control
	let own: Element | null = null

	if (named === null) {
		own = host.closest('form')
	} else if (named !== '') {
		own = host.ownerDocument.querySelector(`#${CSS.escape(named)}`)
	}

	if (own instanceof HTMLFormElement) {
		forms.add(own)
	}

	return forms
}

/*
 * The table that set each select's validity error. A select moved to another table may be marked
 * there before the table it left looks again: that one must not clear the other's error.
 */
const errors = new WeakMap<HTMLSelectElement, HTMLElement>()

/** Gives a select the table's validity error. */
export function setError(select: HTMLSelectElement, host: HTMLElement, message: string): void {
	errors.set(select, host)
	select.setCustomValidity(message)
}

/** Takes back the validity error a table gave, unless another table has since given its own. */
export function clearError(select: HTMLSelectElement, host: HTMLElement): void {
	if (errors.get(select) !== host) {
		return
	}

	errors.delete(select)
	select.setCustomValidity('')
}

/** A table's check, as its selects are marked with it. */
export interface Marking {
	host: HTMLElement
	result: Review
	/* The selects the table gave a validity error to, so it can take the error back. */
	invalidated: Set<HTMLSelectElement>
}

/** Shows one file's state on its select and its row. */
export function markSelect(
	select: HTMLSelectElement,
	{ host, result, invalidated }: Marking,
): void {
	const id = select.dataset.row ?? select.name
	const conflict = result.conflicts.has(id)
	const invalid = result.invalid.has(id)
	const row = select.closest('tr')
	const note = select.dataset.conflictNote

	if (conflict || invalid) {
		select.setAttribute('aria-invalid', 'true')
	} else if (select.hasAttribute('aria-invalid')) {
		select.removeAttribute('aria-invalid')
	}

	if (note !== undefined) {
		const message = host.querySelector<HTMLElement>(`#${CSS.escape(note)}`)

		if (message?.hidden === conflict) {
			message.hidden = !conflict
		}

		describeBy(select, note, conflict)
	}

	// A form sent without this element's button, as by Enter in another field, is held too
	if (conflict || invalid) {
		setError(
			select,
			host,
			conflict ? (select.dataset.conflictMessage ?? CONFLICT_MESSAGE) : INVALID_MESSAGE,
		)
		invalidated.add(select)
	} else if (invalidated.delete(select)) {
		clearError(select, host)
	}

	if (row !== null) {
		flag(row, 'data-conflict', conflict || invalid)
		flag(row, 'data-dirty', result.dirty.has(id))
	}
}

/**
 * The buttons that approve what the table says: named in `approve`, or else its forms' submits.
 * A submit with `formnovalidate` turns the decision down, so it is never one of them.
 */
export function approveButtons(host: HTMLElement, forms: Set<HTMLFormElement>): Submitter[] {
	const named = host.getAttribute('approve')

	if (named !== null) {
		return named.split(/\s+/u).flatMap((id) => {
			const button = id === '' ? null : host.ownerDocument.querySelector(`#${CSS.escape(id)}`)

			return button instanceof HTMLButtonElement || button instanceof HTMLInputElement
				? [button]
				: []
		})
	}

	return [...forms].flatMap((form) =>
		[...form.elements].flatMap((element) =>
			isSubmitter(element) && !element.hasAttribute('formnovalidate') ? [element] : [],
		),
	)
}

/**
 * Holds `wanted` disabled for the table and lets go of the other buttons it `held`. Gives back
 * the buttons now held.
 */
export function govern(
	table: HTMLElement,
	held: ReadonlySet<Submitter>,
	wanted: Submitter[],
): Set<Submitter> {
	const now = new Set(wanted)

	for (const button of held) {
		if (!now.has(button)) {
			unclaim(button, table)
		}
	}

	for (const button of now) {
		claim(button, table)
	}

	return now
}
