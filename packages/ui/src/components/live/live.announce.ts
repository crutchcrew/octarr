/**
 * Says a message in the page's one polite live region. Each message is a new node, so the same
 * words are read again the next time.
 */
export function announce(message: string): void {
	let region = document.querySelector<HTMLElement>('[data-oc-live-announcer]')

	if (region === null) {
		region = document.createElement('div')
		region.dataset.ocLiveAnnouncer = ''
		region.setAttribute('role', 'status')
		region.className = 'sr-only'
		document.body.append(region)
	}

	const text = document.createElement('span')

	text.textContent = message
	region.replaceChildren(text)
}
