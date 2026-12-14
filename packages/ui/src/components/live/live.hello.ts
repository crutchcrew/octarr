import { parseHello } from './live.change'
import type { Page } from './live.page'

/**
 * Whether the page missed a change between its render and its stream, as the document's first
 * `hello` tells. The page says the version it was drawn at in
 * `<meta name="oc-live-version" content="…">`, read once with the stream's address; a `hello`
 * ahead of it means a change came in between, which no `change` event will ever say. Only the
 * document's first `hello` counts, and not when the connection that brought it already had every
 * region fetch, after a break: that fetch covers it. A page without the meta skips the check.
 */
export function missedBeforeHello(page: Page, data: string, reopened: boolean): boolean {
	const hello = parseHello(data)

	if (page.greeted || hello === undefined) {
		return false
	}

	page.greeted = true

	return !reopened && page.rendered !== undefined && hello.version > page.rendered
}
