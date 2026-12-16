import { toast, type ToastType } from '@ui-sdk/web/toast'

const types: readonly ToastType[] = ['default', 'success', 'error', 'info', 'warning']

/* A toast the server wrote into the page: it joins the queue once, and its element is gone. */
class ToastElement extends HTMLElement {
	public connectedCallback(): void {
		const { title, description } = this.dataset
		const type = types.find((name) => name === this.dataset.type)

		toast({ title, description, type })
		this.remove()
	}
}

customElements.define('octarr-toast', ToastElement)
