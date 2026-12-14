import { afterEach, describe, expect, it, mock } from 'bun:test'

import { morph, snapshot } from './live.morph'
import { fakeServer } from './live.testing'

/* An element that writes on itself and on the button it wraps as it upgrades, the way the SDK's do. */
class Upgrading extends HTMLElement {
	public connectedCallback(): void {
		this.setAttribute('role', 'group')
		this.querySelector('button')?.setAttribute('aria-haspopup', 'menu')
	}
}

if (customElements.get('test-upgrading') === undefined) {
	customElements.define('test-upgrading', Upgrading)
}

/* Puts the server's markup on the page and takes it for what the server sent. */
function region(html: string): HTMLElement {
	const root = document.createElement('div')

	root.innerHTML = html
	document.body.append(root)
	snapshot(root)

	return root
}

describe('live morph', () => {
	afterEach(() => {
		document.body.replaceChildren()
		mock.restore()
	})

	it('changes text and attributes on the elements that are there', () => {
		const root = region('<p class="quiet">12%</p><progress value="12"></progress>')
		const paragraph = root.querySelector('p')
		const bar = root.querySelector('progress')

		const result = morph(root, '<p class="loud">64%</p><progress value="64"></progress>')

		expect(root.querySelector('p')).toBe(paragraph)
		expect(root.querySelector('progress')).toBe(bar)
		expect(root.innerHTML).toBe('<p class="loud">64%</p><progress value="64"></progress>')
		expect(result).toEqual({ changed: true, partial: false })
	})

	it('reports no change when the server sent the same again', () => {
		const root = region('<ul><li id="a">One</li></ul>')

		const result = morph(root, '<ul><li id="a">One</li></ul>')

		expect(result).toEqual({ changed: false, partial: false })
	})

	it('moves, adds and removes rows by their id, keeping the ones that stay', () => {
		const root = region('<ul><li id="a">A</li><li id="b">B</li><li id="c">C</li></ul>')
		const [a, , c] = root.querySelectorAll('li')

		morph(root, '<ul><li id="d">D</li><li id="c">C2</li><li id="a">A</li></ul>')

		const rows = [...root.querySelectorAll('li')]

		expect(rows.map((row) => row.textContent)).toEqual(['D', 'C2', 'A'])
		expect(rows[1]).toBe(c)
		expect(rows[2]).toBe(a)
	})

	it('leaves text the page rewrote until the server sends other text', () => {
		const root = region('<time datetime="2026-12-14T10:00Z">Dec 14, 10:00</time>')
		const time = root.querySelector('time')

		if (time) {
			time.textContent = '2 minutes ago'
		}

		const same = morph(root, '<time datetime="2026-12-14T10:00Z">Dec 14, 10:00</time>')
		const kept = time?.textContent
		const other = morph(root, '<time datetime="2026-12-14T10:05Z">Dec 14, 10:05</time>')

		expect(same).toEqual({ changed: false, partial: false })
		expect(kept).toBe('2 minutes ago')
		expect(other.changed).toBe(true)
		expect(time?.textContent).toBe('Dec 14, 10:05')
	})

	it("takes the text of a row it added for the server's, too", () => {
		const root = region('<ul></ul>')

		morph(root, '<ul><li id="a">12%</li></ul>')

		const row = root.querySelector('li')

		if (row) {
			row.textContent = 'rewritten'
		}

		const result = morph(root, '<ul><li id="a">12%</li></ul>')

		expect(result.changed).toBe(false)
		expect(row?.textContent).toBe('rewritten')
	})

	it('replaces a node of another kind', () => {
		const root = region('<p>Nothing is downloading.</p>')

		morph(root, '<ul><li id="a">A</li></ul>')

		expect(root.innerHTML).toBe('<ul><li id="a">A</li></ul>')
	})

	it('keeps what a script put on an element, and still follows the server', () => {
		const root = region('<button class="quiet" title="Old">Menu</button>')
		const button = root.querySelector('button')

		button?.setAttribute('aria-expanded', 'false')

		if (button) {
			button.dataset.slot = 'menu-trigger'
		}

		morph(root, '<button class="loud">Menu</button>')

		expect(button?.getAttribute('aria-expanded')).toBe('false')
		expect(button?.dataset.slot).toBe('menu-trigger')
		expect(button?.className).toBe('loud')
		expect(button?.hasAttribute('title')).toBe(false)
	})

	it('leaves an attribute alone that a script changed and the server did not', () => {
		const root = region('<section hidden data-slot="button">Panel</section>')
		const section = root.querySelector('section')

		if (section) {
			section.hidden = false
			section.dataset.slot = 'panel'
		}

		morph(root, '<section hidden data-slot="button">Panel</section>')

		expect(section?.hasAttribute('hidden')).toBe(false)
		expect(section?.dataset.slot).toBe('panel')
	})

	it('strips nothing from an element that upgraded before the region was first read', () => {
		const root = region('<test-upgrading><button>Menu</button></test-upgrading>')
		const button = root.querySelector('button')

		morph(root, '<test-upgrading class="wide"><button disabled>Menu</button></test-upgrading>')

		expect(root.querySelector('test-upgrading')?.getAttribute('role')).toBe('group')
		expect(root.querySelector('test-upgrading')?.className).toBe('wide')
		expect(button?.getAttribute('aria-haspopup')).toBe('menu')
		expect(button?.disabled).toBe(true)
	})

	it('remembers what it inserted, so a later swap can take an attribute away again', () => {
		const root = region('<ul></ul>')

		morph(
			root,
			'<ul><li><test-upgrading class="wide"><button disabled>Menu</button></test-upgrading></li></ul>',
		)
		morph(root, '<ul><li><test-upgrading><button>Menu</button></test-upgrading></li></ul>')

		expect(root.querySelector('test-upgrading')?.hasAttribute('class')).toBe(false)
		expect(root.querySelector('test-upgrading')?.getAttribute('role')).toBe('group')
		expect(root.querySelector('button')?.disabled).toBe(false)
		expect(root.querySelector('button')?.getAttribute('aria-haspopup')).toBe('menu')
	})

	it('keeps a details open that the reader opened, and one closed that they closed', () => {
		const root = region(
			'<details id="a"><summary>A</summary>One</details><details id="b" open><summary>B</summary>Two</details>',
		)

		const [a, b] = root.querySelectorAll('details')

		a.open = true
		b.open = false

		morph(
			root,
			'<details id="b" open><summary>B</summary>Two, updated</details><details id="a"><summary>A</summary>One, updated</details>',
		)

		expect(a.open).toBe(true)
		expect(b.open).toBe(false)
		expect(a.textContent).toBe('AOne, updated')
	})

	it('opens a details when the server changed its mind about it', () => {
		const root = region('<details id="a"><summary>A</summary>One</details>')

		morph(root, '<details id="a" open><summary>A</summary>One</details>')

		expect(root.querySelector('details')?.open).toBe(true)
	})

	it('drops the scripts of a fragment, so none of them runs', () => {
		const root = region('<p>Old</p>')

		document.title = 'untouched'
		morph(
			root,
			'<p>New</p><script>document.title = "ran"</script><div><script type="module">document.title = "ran"</script></div>',
		)

		expect(root.querySelector('script')).toBeNull()
		expect(root.innerHTML).toBe('<p>New</p><div></div>')
		expect(document.title).toBe('untouched')
	})

	it('writes no handler and no code address from a fragment, and takes none the page came with', () => {
		const root = region(
			'<a id="a" href="/one">One</a><img id="b" src="data:image/png;base64,AAAA">',
		)

		morph(
			root,
			`<a id="a" href="${['java', 'script:theirs()'].join('')}" onclick="theirs()">One</a><img id="b" src="data:image/png;base64,BBBB"><iframe src="/theirs"></iframe>`,
		)

		expect(root.innerHTML).toBe('<a id="a">One</a><img id="b" src="data:image/png;base64,AAAA">')
	})

	it('keeps an input without an id that moved past a row with one', () => {
		const root = region('<ul><li id="a">A</li><input name="note"><p>Old</p></ul>')
		const input = root.querySelector('input')
		const paragraph = root.querySelector('p')

		if (input) {
			input.value = 'typed'
		}

		morph(root, '<ul><input name="note"><p>New</p><li id="a">A</li></ul>')

		expect(root.querySelector('input')).toBe(input)
		expect(root.querySelector('input')?.value).toBe('typed')
		expect(root.querySelector('p')).toBe(paragraph)
		expect(root.querySelector('ul')?.innerHTML).toBe(
			'<input name="note"><p>New</p><li id="a">A</li>',
		)
	})

	it('takes nothing out of a region inside the region, whatever ids the fragment names', () => {
		// A region on the page asks for the stream, which no spec may ask the network for
		fakeServer()

		const root = region('<oc-live src="/inner"><p id="row">Inner</p></oc-live><p>Outer</p>')
		const inner = root.querySelector('#row')

		morph(root, '<oc-live src="/inner"><p id="theirs">Other</p></oc-live><p id="row">Outer</p>')

		expect(root.querySelector('oc-live')?.firstElementChild).toBe(inner)
		expect(inner?.textContent).toBe('Inner')
		expect(root.lastElementChild?.textContent).toBe('Outer')
		expect(root.lastElementChild).not.toBe(inner)
	})

	it('leaves the content of a region inside the region to that region', () => {
		fakeServer()

		const root = region('<oc-live src="/inner" class="old"><p>Inner, as it is</p></oc-live>')

		morph(root, '<oc-live src="/inner" class="new"><p>Inner, from the outer fragment</p></oc-live>')

		expect(root.querySelector('oc-live')?.className).toBe('new')
		expect(root.querySelector('p')?.textContent).toBe('Inner, as it is')
	})

	it('swaps the content of a template as a whole', () => {
		const root = region('<template><p>Old</p></template>')

		morph(root, '<template><p>New</p></template>')

		expect(root.querySelector('template')?.innerHTML).toBe('<p>New</p>')
	})
})
