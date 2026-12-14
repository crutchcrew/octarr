/*
 * What the reader is using while a region is swapped, which a swap neither changes nor takes
 * away, and the focus, which it gives back.
 */

/** The elements in use right now. */
export type Busy = ReadonlySet<Element>

function isOpenPopover(element: Element): boolean {
	try {
		return element.matches(':popover-open')
	} catch {
		// An engine without the popover API has no open popover
		return false
	}
}

/* An open SDK popup is driven by the elements around it, so its whole component is one unit. */
function componentOf(element: Element, root: Element): Element {
	let top = element

	while (
		top.parentElement !== null &&
		top.parentElement !== root &&
		top.parentElement.localName.startsWith('ui-')
	) {
		top = top.parentElement
	}

	return top
}

/**
 * What the reader is using inside `root`: the control they type in or choose from, and every open
 * dialog, menu or other popup. The SDK shows its popups with the popover API.
 */
export function busyIn(root: Element): Busy {
	const busy = new Set<Element>()
	const active = document.activeElement

	if (
		active !== null &&
		active !== root &&
		root.contains(active) &&
		active.matches('input, textarea, select, [contenteditable]:not([contenteditable="false"])')
	) {
		busy.add(active)
	}

	for (const element of root.querySelectorAll('dialog[open], [popover]')) {
		if (element.localName === 'dialog' || isOpenPopover(element)) {
			busy.add(componentOf(element, root))
		}
	}

	return busy
}

/** Whether a node is in use, or holds something that is. */
export function holdsBusy(node: Node, busy: Busy): boolean {
	for (const element of busy) {
		if (node.contains(element)) {
			return true
		}
	}

	return false
}

/** Whether an element sits inside something in use, which is not taken apart. */
export function insideBusy(element: Element, busy: Busy): boolean {
	for (const used of busy) {
		if (used !== element && used.contains(element)) {
			return true
		}
	}

	return false
}

/* A text control keeps its caret only while it keeps the focus. */
function selectionOf(element: Element | null): [number, number] | undefined {
	if (!(element instanceof HTMLInputElement) && !(element instanceof HTMLTextAreaElement)) {
		return undefined
	}

	try {
		const { selectionStart, selectionEnd } = element

		return selectionStart === null || selectionEnd === null
			? undefined
			: [selectionStart, selectionEnd]
	} catch {
		// An input of a type without a text selection throws on the read
		return undefined
	}
}

/**
 * Notes where the focus is inside `root`. The function it returns puts the focus back, with the
 * caret where it was, if the element is still on the page and lost it by being moved.
 */
export function keepFocus(root: Element): () => void {
	const active = root.contains(document.activeElement) ? document.activeElement : null
	const selection = selectionOf(active)

	return () => {
		if (
			!(active instanceof HTMLElement) ||
			!active.isConnected ||
			document.activeElement === active
		) {
			return
		}

		active.focus({ preventScroll: true })

		if (
			selection !== undefined &&
			(active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement)
		) {
			active.setSelectionRange(...selection)
		}
	}
}
