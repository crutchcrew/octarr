import { describe, expect, it } from 'bun:test'

import { clean, isRefused } from './live.clean'

/* Parses the HTML where nothing runs, cleans it and hands back what is left. */
function cleaned(html: string): HTMLTemplateElement {
	const template = document.createElement('template')

	template.innerHTML = html
	clean(template.content)

	return template
}

/* An address that is code. Written in two parts: whole, the linter takes it for a link somebody wrote. */
const CODE = ['java', 'script:theirs()'].join('')

describe('live fragment cleaning', () => {
	it.each([
		['a script', '<script>document.title = "ran"</script>'],
		['a module script', '<script type="module" src="/theirs.js"></script>'],
		['a script in SVG', '<svg><script>document.title = "ran"</script></svg>'],
		['a script in MathML', '<math><mtext><script>document.title = "ran"</script></mtext></math>'],
		['a frame', '<iframe src="/theirs"></iframe>'],
		['an object', '<object data="/theirs"></object>'],
		['an embed', '<embed src="/theirs">'],
		['a base', '<base href="https://elsewhere.test/">'],
		['a meta', '<meta http-equiv="refresh" content="0; url=https://elsewhere.test/">'],
		['a link', '<link rel="stylesheet" href="https://elsewhere.test/theirs.css">'],
	])('drops %s, wherever it is', (_what, refused) => {
		const template = cleaned(`<p>Kept</p>${refused}<div><span>${refused}</span></div>`)

		expect(
			template.content.querySelector('script, iframe, object, embed, base, meta, link'),
		).toBeNull()
		expect(template.content.querySelector('p')?.textContent).toBe('Kept')
	})

	it('cleans the content of a template too, however deep', () => {
		const template = cleaned(
			'<template><p onclick="theirs()">Kept</p><script>theirs()</script><template><iframe></iframe></template></template>',
		)

		const outer = template.content.querySelector('template')
		const inner = outer?.content.querySelector('template')

		expect(outer?.content.querySelector('script')).toBeNull()
		expect(outer?.content.querySelector('p')?.hasAttribute('onclick')).toBe(false)
		expect(inner?.content.querySelector('iframe')).toBeNull()
	})

	it('drops every handler attribute and keeps the others', () => {
		const template = cleaned(
			'<button class="row" onclick="theirs()" ONMOUSEOVER="theirs()">Go</button>',
		)

		const button = template.content.querySelector('button')

		expect(button?.getAttributeNames()).toEqual(['class'])
	})

	it.each([
		['href', CODE],
		['href', ' \tJaVa\nScRiPt:theirs()'],
		['href', '\u0001javascript:theirs()'],
		['src', 'data:text/html,<p>Theirs</p>'],
		['action', 'vbscript:theirs()'],
		['formaction', CODE],
		['xlink:href', CODE],
		['onclick', 'theirs()'],
		['ONLOAD', 'theirs()'],
	])('refuses %s="%s"', (name, value) => {
		const refused = isRefused(name, value)

		expect(refused).toBe(true)
	})

	it.each([
		['href', '/downloads/dune'],
		['href', 'https://elsewhere.test/'],
		['href', 'mailto:someone@octarr.test'],
		['action', '/downloads/remove'],
		['src', '/covers/dune.jpg'],
		['title', CODE],
		['data-on', 'yes'],
	])('lets %s="%s" through', (name, value) => {
		const refused = isRefused(name, value)

		expect(refused).toBe(false)
	})

	it('drops a code address from the element that carries it, and keeps the element', () => {
		const template = cleaned(
			`<a href="${CODE}">One</a><form action="/remove"><button formaction=" ${CODE}">Go</button></form>`,
		)

		expect(template.innerHTML).toBe('<a>One</a><form action="/remove"><button>Go</button></form>')
	})
})
