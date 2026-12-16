import { afterEach, describe, expect, it } from 'bun:test'

import { busyIn } from './live.busy'
import { morph, snapshot } from './live.morph'

/* Puts the server's markup on the page and takes it for what the server sent. */
function region(html: string): HTMLElement {
	const root = document.createElement('div')

	root.innerHTML = html
	document.body.append(root)
	snapshot(root)

	return root
}

describe('live busy', () => {
	afterEach(() => {
		document.body.replaceChildren()
	})

	it('counts the control the reader types in as in use, and a focused button as not', () => {
		const root = region('<input id="note"><button>Remove</button>')
		const input = root.querySelector('input')

		input?.focus()

		const typing = [...busyIn(root)]

		root.querySelector('button')?.focus()

		expect(typing).toEqual(input ? [input] : [])
		expect(busyIn(root).size).toBe(0)
	})

	it('counts the component around an open popup as in use, and an open details as not', () => {
		const root = region(
			'<details open><summary>More</summary></details><ui-menu><ui-menu-trigger><button>Row</button></ui-menu-trigger><dialog open>Items</dialog></ui-menu>',
		)

		const busy = [...busyIn(root)]

		expect(busy).toEqual([...root.querySelectorAll('ui-menu')])
	})

	it('leaves the control the reader types in exactly as it is, and says the swap is partial', () => {
		const root = region('<label>Note <input id="note" value="server"></label><p>Old</p>')
		const input = root.querySelector('input')

		input?.focus()
		input?.setAttribute('aria-invalid', 'true')

		if (input) {
			input.value = 'typed by the reader'
		}

		const result = morph(
			root,
			'<label>Note <input id="note" value="changed" class="new"></label><p>New</p>',
		)

		expect(document.activeElement).toBe(input)
		expect(input?.value).toBe('typed by the reader')
		expect(input?.getAttribute('value')).toBe('server')
		expect(input?.hasAttribute('class')).toBe(false)
		expect(root.querySelector('p')?.textContent).toBe('New')
		expect(result).toEqual({ changed: true, partial: true })
	})

	it('does not take away the control the reader types in', () => {
		const root = region('<ul><li id="a"><input id="note"></li><li id="b">B</li></ul>')
		const input = root.querySelector('input')

		input?.focus()

		const result = morph(root, '<ul><li id="b">B</li></ul>')

		expect(input?.isConnected).toBe(true)
		expect(document.activeElement).toBe(input)
		expect(result.partial).toBe(true)
	})

	it('keeps the focus on a button whose row moves', () => {
		const root = region(
			'<ul><li id="a"><button id="remove-a">Remove</button></li><li id="b">B</li></ul>',
		)

		const button = root.querySelector('button')

		button?.focus()

		const result = morph(
			root,
			'<ul><li id="b">B</li><li id="a"><button id="remove-a">Remove</button></li></ul>',
		)

		expect(root.querySelector('li:last-child button')).toBe(button)
		expect(document.activeElement).toBe(button)
		expect(result.partial).toBe(false)
	})

	it('moves the rows around a row the reader types in, not that row', () => {
		const root = region('<ul><li id="a">A</li><li id="b"><input id="note"></li></ul>')
		const input = root.querySelector('input')
		const taken = new Set<Node>()

		const observer = new MutationObserver(() => {
			// Read with `takeRecords`, before any is delivered
		})

		input?.focus()
		observer.observe(root, { childList: true, subtree: true })
		morph(root, '<ul><li id="b"><input id="note"></li><li id="a">A</li></ul>')

		for (const record of observer.takeRecords()) {
			for (const node of record.removedNodes) {
				taken.add(node)
			}
		}

		expect([...root.querySelectorAll('li')].map((row) => row.id)).toEqual(['b', 'a'])
		expect([...taken].map((node) => node.textContent)).toEqual(['A'])
		expect(document.activeElement).toBe(input)
	})

	it('leaves an open dialog and what is in it alone', () => {
		const root = region(
			'<p>Old</p><dialog id="ask" open><h2>Remove it?</h2><button>Remove</button></dialog>',
		)

		const dialog = root.querySelector('dialog')

		const result = morph(root, '<p>New</p><dialog id="ask"><h2>Remove them all?</h2></dialog>')

		expect(dialog?.open).toBe(true)
		expect(dialog?.innerHTML).toBe('<h2>Remove it?</h2><button>Remove</button>')
		expect(root.querySelector('p')?.textContent).toBe('New')
		expect(result).toEqual({ changed: true, partial: true })
	})

	it('keeps the whole component around an open popup, and does not remove it', () => {
		const root = region(
			'<ul><li id="a"><ui-menu><ui-menu-trigger><button>Row</button></ui-menu-trigger><dialog open>Items</dialog></ui-menu></li></ul>',
		)

		const menu = root.querySelector('ui-menu')

		const result = morph(root, '<ul></ul>')

		expect(menu?.isConnected).toBe(true)
		expect(menu?.innerHTML).toContain('<button>Row</button>')
		expect(result.partial).toBe(true)
	})

	it('finishes the swap once the dialog is closed', () => {
		const root = region('<dialog id="ask" open><h2>Remove it?</h2></dialog>')

		morph(root, '<dialog id="ask"><h2>Remove them all?</h2></dialog>')
		root.querySelector('dialog')?.removeAttribute('open')

		const result = morph(root, '<dialog id="ask"><h2>Remove them all?</h2></dialog>')

		expect(root.querySelector('h2')?.textContent).toBe('Remove them all?')
		expect(result.partial).toBe(false)
	})
})
