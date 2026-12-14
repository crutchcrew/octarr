/*
 * What the server last sent for the elements of a region: the base of the three-way merge in
 * `live.morph.ts`. With it the morph can tell what the server changed from what the page did to
 * an element since, and write only the first.
 */

import { isRefused } from './live.clean'

type Attributes = Map<string, string>

const served = new WeakMap<Element, Attributes>()

const servedText = new WeakMap<Element, string>()

/* The attributes a fragment may set. One it may not is no part of what the server sent: it is
   neither written nor, when the page came with it, taken away. */
function attributesOf(element: Element): Attributes {
	const attributes: Attributes = new Map()

	for (const { name, value } of element.attributes) {
		if (!isRefused(name, value)) {
			attributes.set(name, value)
		}
	}

	return attributes
}

/* The text right inside a node, without that of its elements. */
function ownText(node: ParentNode): string {
	return Array.from(node.childNodes, (child) =>
		child instanceof Element ? '' : child.nodeValue,
	).join('\n')
}

/* Whether this very element is its component already. One whose class is known but that has
   not been made into it yet, as on its way into the page, is still as the server sent it. */
function isUpgraded(element: Element): boolean {
	const definition = customElements.get(element.localName)

	return definition !== undefined && element instanceof definition
}

/**
 * Notes an element and all below it as the server's. Unless they are `pristine`, with no script
 * run on them yet, an upgraded custom element and all it wraps are left out: it has written on
 * them, and what is there is no longer the server's alone.
 *
 * A region does this as it joins the page, which is before the elements inside it upgrade
 * whenever its module ran before theirs: the wrapper puts its script first for that, and a region
 * that a script adds to the page always joins before its content upgrades. The one order it
 * cannot be done in is a page that used a component above its first region, so that the
 * component's module ran first. The elements of that component inside the region then have no
 * record until their first swap, which goes by `syncAttributes` without one: what differs from
 * the fragment is written, the page's own state included, and an attribute the server dropped
 * stays. From the second swap on they merge like the rest. A layout that loads the region's
 * module before any other leaves no such element.
 */
export function remember(element: Element, pristine: boolean): void {
	served.set(element, attributesOf(element))
	servedText.set(element, ownText(element))

	for (const child of element.children) {
		if (pristine || !isUpgraded(child)) {
			remember(child, pristine)
		}
	}
}

/**
 * Writes what the server changed since it last sent this element, and says whether that changed
 * the page. With no record of the last time it writes what differs and removes nothing: an
 * attribute the markup lacks may be the page's own.
 */
export function syncAttributes(live: Element, next: Element): boolean {
	const base = served.get(live)
	const attributes = attributesOf(next)
	let changed = false

	for (const [name, value] of attributes) {
		// Whether `<details>` is open is the reader's to say, unless the server is known to have changed it
		const serverChanged = base === undefined ? name !== 'open' : base.get(name) !== value

		if (serverChanged && live.getAttribute(name) !== value) {
			live.setAttribute(name, value)
			changed = true
		}
	}

	for (const name of base?.keys() ?? []) {
		if (!attributes.has(name) && live.hasAttribute(name)) {
			live.removeAttribute(name)
			changed = true
		}
	}

	served.set(live, attributes)

	return changed
}

/**
 * Whether the server sent the same text for this element as last time. Then the text on the page
 * stays as it is, even where the page rewrote it: a time made relative is not put back to a date
 * by every swap.
 */
export function sentSameText(live: Element, next: ParentNode): boolean {
	const text = ownText(next)
	const same = servedText.get(live) === text

	servedText.set(live, text)

	return same
}
