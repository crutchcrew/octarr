/*
 * Brings a region of the page in line with new HTML from the server, changing as little as it can.
 * Written here rather than taken from a library, because of what the page's elements do: an SDK
 * element writes its role, its state and its ids onto itself and onto the native control it wraps
 * as it upgrades, and none of that is in the server's markup. A morph that makes the page equal
 * to the markup strips it all. This one merges three ways: it remembers what the server last sent
 * for a node, writes only what the server changed since, and leaves the page's own changes alone.
 * `live.served.ts` holds that memory.
 */
import { busyIn, holdsBusy, insideBusy, keepFocus, type Busy } from './live.busy'
import { clean } from './live.clean'
import { remember, sentSameText, syncAttributes } from './live.served'

/** What a swap did. */
export interface MorphResult {
	/* Whether the page changed at all. */
	changed: boolean
	/* Whether something was left as it was because the reader is using it. */
	partial: boolean
}

interface Context extends MorphResult {
	/* The region's elements by `id`, to match across a move. */
	ids: Map<string, Element>
	/* The ids of the new content. An element kept for one of them is not reused for another. */
	incoming: Set<string>
	busy: Busy
}

/* Where the next node of the new content goes: before `cursor`, or last without one. */
interface Slot {
	parent: Element
	cursor: ChildNode | null
}

/**
 * Takes the region's content, as it is when its element connects, for what the server sent. Call
 * it once, before the first swap.
 */
export function snapshot(root: Element): void {
	remember(root, false)
}

function isClaimed(node: Node, context: Context): boolean {
	return node instanceof Element && node.id !== '' && context.incoming.has(node.id)
}

/*
 * The node of the page that the new node stands for. An element with an `id` is the one with that
 * `id`, wherever in the region it is. Anything else is the next node in line, if it is of the same
 * kind and not kept for an `id` of the new content.
 */
function findMatch(slot: Slot, next: ChildNode, context: Context): ChildNode | 'skip' | undefined {
	const { parent, cursor } = slot

	if (next instanceof Element && next.id !== '') {
		const known = context.ids.get(next.id)

		if (known === undefined || known.localName !== next.localName || known.contains(parent)) {
			return undefined
		}

		// Taking it out of what the reader is using would take that apart
		if (insideBusy(known, context.busy)) {
			return 'skip'
		}

		context.ids.delete(next.id)

		return known
	}

	// An element is looked for among all that is left, not only next in line: one that moved past
	// a row with an `id` is the same element still, with what was typed into it. Text is not worth
	// the search. An `id` on the page's node alone keeps it in line: the SDK gives its parts ids
	for (let node = cursor; node !== null; node = next instanceof Element ? node.nextSibling : null) {
		if (node.nodeName === next.nodeName && !isClaimed(node, context)) {
			return node
		}
	}

	return undefined
}

function putBefore(slot: Slot, node: ChildNode): void {
	if (slot.cursor === null) {
		slot.parent.append(node)
	} else {
		slot.cursor.before(node)
	}
}

/* Notes a new subtree as the server's before it enters the page, where its elements upgrade. */
function insert(slot: Slot, node: ChildNode, context: Context): void {
	if (node instanceof Element) {
		remember(node, true)
	}

	putBefore(slot, node)
	context.changed = true
}

/*
 * Puts a matched node at the cursor. Something in use is not moved, because leaving the document
 * even for a moment closes a popup and drops the focus: what stands before it steps behind it.
 */
function place(slot: Slot, match: ChildNode, context: Context): void {
	context.changed = true

	if (match.parentNode !== slot.parent || !holdsBusy(match, context.busy)) {
		putBefore(slot, match)

		return
	}

	const behind: Slot = { parent: slot.parent, cursor: match.nextSibling }
	let node = slot.cursor

	while (node !== null && node !== match) {
		const following: ChildNode | null = node.nextSibling

		putBefore(behind, node)
		node = following
	}
}

function removeNode(node: ChildNode, context: Context): void {
	if (holdsBusy(node, context.busy)) {
		context.partial = true

		return
	}

	node.remove()
	context.changed = true
}

function morphChildren(parent: Element, next: ParentNode, context: Context): void {
	const slot: Slot = { parent, cursor: parent.firstChild }

	// Read before the loop, because the nodes leave `next` as they enter the page
	const keepsText = sentSameText(parent, next)
	const nodes = [...next.childNodes]

	for (const node of nodes) {
		const match = findMatch(slot, node, context)

		if (match === 'skip') {
			context.partial = true
		} else if (match === undefined) {
			insert(slot, node, context)
		} else {
			if (match === slot.cursor) {
				slot.cursor = match.nextSibling
			} else {
				place(slot, match, context)
			}

			if (match instanceof Element || !keepsText) {
				morphNode(match, node, context)
			}
		}
	}

	while (slot.cursor !== null) {
		const following = slot.cursor.nextSibling

		removeNode(slot.cursor, context)
		slot.cursor = following
	}
}

function morphNode(live: ChildNode, next: ChildNode, context: Context): void {
	if (!(live instanceof Element) || !(next instanceof Element)) {
		if (live.nodeValue !== next.nodeValue) {
			live.nodeValue = next.nodeValue
			context.changed = true
		}

		return
	}

	if (context.busy.has(live)) {
		context.partial = true

		return
	}

	if (syncAttributes(live, next)) {
		context.changed = true
	}

	// A region inside a region fetches its own content
	if (live.localName === 'oc-live') {
		return
	}

	if (live instanceof HTMLTemplateElement && next instanceof HTMLTemplateElement) {
		if (live.innerHTML !== next.innerHTML) {
			live.innerHTML = next.innerHTML
			context.changed = true
		}

		return
	}

	morphChildren(live, next, context)
}

/* The elements with an `id` that are this region's to match: not those of a region inside it. */
function keyed(root: ParentNode): Element[] {
	return [...root.querySelectorAll('[id]')].filter((element) => {
		const region = element.parentElement?.closest('oc-live')

		return region === null || region === undefined || region === root || !root.contains(region)
	})
}

/**
 * Makes the content of `root` that of `html`, node by node. Elements that stay are the same
 * elements after, so they keep their focus, their scroll offset, what was typed into them and
 * whatever state a script gave them. What the reader is using right now is left exactly as it is,
 * and `partial` says so: swap again once they are done.
 *
 * The HTML is parsed where nothing runs, and before any of it reaches the page it loses (see
 * `live.clean.ts`):
 *
 * - `script`, `iframe`, `frame`, `object`, `embed`, `base`, `meta` and `link` elements, in HTML,
 *   SVG and MathML, and inside a `<template>`;
 * - every `on…` attribute;
 * - a `javascript:`, `vbscript:` or `data:` address in `href`, `src`, `action`, `formaction` or
 *   `xlink:href`.
 *
 * That is the second line. The first is the page's content security policy, and the fragment
 * being this server's own escaped HTML: the morph is no sanitizer, and HTML from a stranger is
 * not made safe by it.
 *
 * Known limit: a row with an `id` that the server moves to another parent while the reader types
 * in it is moved all the same. The focus and the caret are put back, a character that was being
 * composed is not. Within one parent the row stays where it is and the others move around it.
 */
export function morph(root: Element, html: string): MorphResult {
	const template = document.createElement('template')

	template.innerHTML = html
	clean(template.content)

	const context: Context = {
		changed: false,
		partial: false,
		ids: new Map(keyed(root).map((element) => [element.id, element])),
		incoming: new Set(keyed(template.content).map((element) => element.id)),
		busy: busyIn(root),
	}

	const restoreFocus = keepFocus(root)

	morphChildren(root, template.content, context)
	restoreFocus()

	return { changed: context.changed, partial: context.partial }
}
