import { afterEach, describe, expect, it } from 'bun:test'

import { morph, snapshot } from './live.morph'

/* A component that writes on itself and on what it wraps as it upgrades, the way the SDK's do. */
function writing(): CustomElementConstructor {
	return class extends HTMLElement {
		public connectedCallback(): void {
			this.dataset.state = 'open'
			this.querySelector('button')?.setAttribute('aria-expanded', 'true')
			this.querySelector('span')?.replaceChildren('3 minutes ago')
		}
	}
}

/* What the server rendered into the page. */
function rendered(tag: string): string {
	return `<${tag} data-state="closed" class="old"><button aria-expanded="false" data-gone="soon">Menu</button><span>Dec 14</span></${tag}>`
}

/* What its fragment says later: another class, one attribute dropped, nothing else. */
function fetched(tag: string): string {
	return `<${tag} data-state="closed" class="new"><button aria-expanded="false">Menu</button><span>Dec 14</span></${tag}>`
}

describe('live baseline', () => {
	afterEach(() => {
		document.body.replaceChildren()
	})

	it('merges from the first swap when the region joined before its content upgraded', () => {
		const root = document.createElement('div')

		root.innerHTML = rendered('test-late')
		document.body.append(root)
		snapshot(root)
		customElements.define('test-late', writing())

		const upgraded = root.querySelector<HTMLElement>('test-late')?.dataset.state
		const result = morph(root, fetched('test-late'))

		expect(upgraded).toBe('open')
		expect(root.innerHTML).toBe(
			'<test-late data-state="open" class="new"><button aria-expanded="true">Menu</button><span>3 minutes ago</span></test-late>',
		)
		expect(result).toEqual({ changed: true, partial: false })
	})

	it('writes over a component that upgraded before the region joined once, and merges after', () => {
		const root = document.createElement('div')

		customElements.define('test-early', writing())
		root.innerHTML = rendered('test-early')
		document.body.append(root)
		snapshot(root)
		morph(root, fetched('test-early'))

		const first = root.innerHTML
		const host = root.querySelector('test-early')

		host?.setAttribute('class', 'new open')
		host?.querySelector('button')?.setAttribute('aria-expanded', 'true')
		host?.querySelector('span')?.replaceChildren('4 minutes ago')

		const second = morph(root, fetched('test-early'))

		expect(first).toBe(
			'<test-early data-state="closed" class="new"><button aria-expanded="false" data-gone="soon">Menu</button><span>Dec 14</span></test-early>',
		)
		expect(second).toEqual({ changed: false, partial: false })
		expect(root.innerHTML).toBe(
			'<test-early data-state="closed" class="new open"><button aria-expanded="true" data-gone="soon">Menu</button><span>4 minutes ago</span></test-early>',
		)
	})
})
