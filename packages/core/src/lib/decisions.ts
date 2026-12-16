/** The playbook whose decisions import a mapping the owner approved on its review page. */
export const REVIEWED_PLAYBOOK = 'import-reviewed'

/**
 * The review page of a decision that imports a reviewed mapping, or null for any other. Such a
 * decision is approved from its page, once the mapping is: approving it alone imports nothing.
 */
export function mappingHref(decision: {
	service: string
	playbook: string
	id: string
}): string | null {
	return decision.service === 'healer' && decision.playbook === REVIEWED_PLAYBOOK
		? `/healer/mapping?${new URLSearchParams({ decision: decision.id })}`
		: null
}
