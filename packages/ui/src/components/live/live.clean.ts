/*
 * What a fragment may not bring into the page. The fragment is this server's own HTML, and the
 * page's content security policy is what keeps a script from running. This is the line behind
 * it, for the day one of the two slips: it is no sanitizer and takes no stranger's HTML.
 */

/* Elements that run code, load a document into the page or change how the page reads its addresses. */
const REFUSED_ELEMENTS = 'script, iframe, frame, object, embed, base, meta, link'

/* Attributes whose value is an address the browser may go to or load. */
const ADDRESSES = new Set(['href', 'src', 'action', 'formaction', 'xlink:href'])

/* The schemes of addresses that are code or a document of their own, not a place on a server. */
const REFUSED_SCHEMES = new Set(['javascript', 'vbscript', 'data'])

/**
 * Whether an attribute is one a fragment may not set: an event handler, or an address that is
 * code. The scheme is read the way the browser reads it, past control characters and whitespace
 * and in any case.
 */
export function isRefused(name: string, value: string): boolean {
	const attribute = name.toLowerCase()

	if (attribute.startsWith('on')) {
		return true
	}

	const address = Array.from(value, (character) => (character > ' ' ? character : '')).join('')
	const colon = address.indexOf(':')
	const scheme = address.slice(0, Math.max(colon, 0)).toLowerCase()

	return ADDRESSES.has(attribute) && REFUSED_SCHEMES.has(scheme)
}

/**
 * Takes out of a parsed fragment what it may not bring, before any of it reaches the page: the
 * refused elements wherever they are, HTML, SVG or MathML, and the refused attributes of every
 * element left. The content of a `<template>` is cleaned the same way.
 */
export function clean(content: DocumentFragment): void {
	for (const element of content.querySelectorAll(REFUSED_ELEMENTS)) {
		element.remove()
	}

	for (const element of content.querySelectorAll('*')) {
		// A copy, because the list shrinks as attributes leave it
		const attributes = [...element.attributes]

		for (const { name, value } of attributes) {
			if (isRefused(name, value)) {
				element.removeAttribute(name)
			}
		}

		if (element instanceof HTMLTemplateElement) {
			clean(element.content)
		}
	}
}
