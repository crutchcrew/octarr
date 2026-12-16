import type { BadgeVariant } from '@octarr/ui/badge'

import type { CompletenessQuery } from '#/server/engine/api/healer-completeness'
import type { ExplainQuery } from '#/server/engine/api/healer-explain'
import type { IncidentFilters } from '#/server/engine/api/healer-incidents'

/** How a page says one of the engine's words, and the badge it gets. */
export interface Label {
	label: string
	variant: BadgeVariant
}

/** A word the engine writes in snake case, as a page says it: `no_metadata` is "No metadata". */
export function spoken(word: string): string {
	const words = word.replaceAll('_', ' ').trim()

	return `${words.charAt(0).toUpperCase()}${words.slice(1)}`
}

/** Where a proposal of the healer stands, as the kernel has it now. */
const proposalStates = new Map<string, string>([
	['shadow', 'Recorded in shadow: nothing is sent while the playbook observes'],
	['needs_decision', 'Waits for your decision'],
	['approved', 'Approved, not carried out yet'],
	['denied', 'Denied: nothing was changed'],
	['expired', 'Expired unanswered: nothing was changed'],
	['cancelled', 'Cancelled: nothing was changed'],
	['pending', 'Approved, about to run'],
	['executing', 'Running'],
	['succeeded', 'Done'],
	['already_done', 'Already done: nothing was sent'],
	['failed', 'Failed'],
	['blocked', 'Blocked before anything was sent'],
	['refused', 'Refused before anything was sent'],
	['undone', 'Done, then undone'],
	['needs_reverify', 'Being checked again after a restart'],
])

/** Where a proposal stands, in words; `null` when nothing was proposed yet. */
export function proposalState(word: string | null): string {
	if (word === null) {
		return 'Not proposed yet'
	}

	return proposalStates.get(word) ?? spoken(word)
}

/** How each answer of an app reads, and the badge it gets. */
const reaches = new Map<string, Label>([
	['up', { label: 'Answers', variant: 'success' }],
	['timeout', { label: 'Timed out', variant: 'warning' }],
	['unauthorized', { label: 'Key refused', variant: 'destructive' }],
	['server_error', { label: 'Server error', variant: 'destructive' }],
	['unreachable', { label: 'Unreachable', variant: 'destructive' }],
	['unreadable', { label: 'Unreadable answer', variant: 'warning' }],
])

/** How an app answered the last pass that asked it. */
export function reach(name: string): Label {
	return reaches.get(name) ?? { label: spoken(name), variant: 'neutral' }
}

/** How a queue row is tied to its download. */
const links = new Map<string, Label>([
	['joined', { label: 'Joined', variant: 'success' }],
	['ghost', { label: 'Ghost', variant: 'destructive' }],
	['pending', { label: 'Not seen lately', variant: 'warning' }],
	['unchecked', { label: 'Not checked', variant: 'neutral' }],
])

/** A queue row's link to the download client. */
export function link(name: string): Label {
	return links.get(name) ?? { label: spoken(name), variant: 'neutral' }
}

/** How a season of the coverage grid reads, and its badge. */
const seasons = new Map<string, Label>([
	['complete', { label: 'Complete', variant: 'success' }],
	['missing', { label: 'Missing', variant: 'destructive' }],
	['not_covered', { label: 'Not covered', variant: 'warning' }],
	['unmonitored', { label: 'Unmonitored', variant: 'neutral' }],
	['not_due', { label: 'Not due', variant: 'info' }],
	['partial', { label: 'Partial', variant: 'accent' }],
])

/** A season's status in the coverage grid. */
export function season(name: string): Label {
	return seasons.get(name) ?? { label: spoken(name), variant: 'neutral' }
}

/** A share from thousandths, as a page shows it: `437` is "43.7%". */
export function permille(value: number): string {
	const clamped = Math.min(Math.max(value, 0), 1000)

	return `${(clamped / 10).toFixed(clamped % 10 === 0 ? 0 : 1)}%`
}

/** Where an incident stands, and its badge. */
const incidentStates = new Map<string, Label>([
	['open', { label: 'Open', variant: 'warning' }],
	['acting', { label: 'Acting', variant: 'info' }],
	['needs_decision', { label: 'Needs a decision', variant: 'accent' }],
	['escalated', { label: 'Escalated', variant: 'destructive' }],
	['resolved', { label: 'Resolved', variant: 'success' }],
])

/** An incident's state. */
export function incidentState(name: string): Label {
	return incidentStates.get(name) ?? { label: spoken(name), variant: 'neutral' }
}

/** What each class of action leaves to the owner, and its badge. */
const classes = new Map<string, Label>([
	['A0', { label: 'A0 · report', variant: 'neutral' }],
	['A1', { label: 'A1 · automatic', variant: 'info' }],
	['A2', { label: 'A2 · within limits', variant: 'accent' }],
	['A3', { label: 'A3 · needs approval', variant: 'warning' }],
	['ESC', { label: 'ESC · a person', variant: 'destructive' }],
])

/** A proposal's class of action. */
export function actionClass(name: string): Label {
	return classes.get(name) ?? { label: name, variant: 'neutral' }
}

/** The stages of the pipeline a cause belongs to, as a page names them. */
const stages = new Map<string, string>([
	['requests', 'Requests'],
	['metadata', 'Metadata'],
	['search', 'Search'],
	['release_decision', 'Release decision'],
	['download_client', 'Download client'],
	['import', 'Import'],
	['library', 'Library'],
	['platform', 'Platform'],
])

/** A stage of the pipeline. */
export function stage(name: string): string {
	return stages.get(name) ?? spoken(name)
}

/** The page that explains one incident. */
export function incidentHref(id: number | string): string {
	return `/healer/incidents/${encodeURIComponent(`${id}`)}`
}

/**
 * The incident key an address names. The route hands its part over as it was written, encoded as
 * {@link incidentHref} encodes it; one that does not decode is taken as written, and names none.
 */
export function incidentKey(part?: string): string {
	if (part === undefined) {
		return ''
	}

	try {
		return decodeURIComponent(part)
	} catch {
		return part
	}
}

/** The page that explains one item, by its key. */
export function explainHref(key: string): string {
	return `/healer/explain?${new URLSearchParams({ key })}`
}

/** A value the engine echoed back of what it was asked. */
export type Echoed = string | number | boolean | null

/**
 * The values of `asked` as the engine took them: each one it echoed back, as it echoed it, and
 * none it did not. A page renders these and never its own address: the engine scrubs a credential
 * out of what it echoes, and an address holds whatever was typed in it.
 */
export function echoed(
	asked: URLSearchParams,
	echo?: ReadonlyMap<string, Echoed>,
): URLSearchParams {
	const kept = new URLSearchParams()

	for (const name of new Set(asked.keys())) {
		const value = echo?.get(name) ?? null

		if (value === true) {
			kept.set(name, '1')
		} else if (value !== null && value !== false) {
			kept.set(name, `${value}`)
		}
	}

	return kept
}

/** What the explain route echoed, by the names its query takes. */
export function explainEcho(query: ExplainQuery): ReadonlyMap<string, Echoed> {
	return new Map<string, Echoed>([
		['key', query.key],
		['type', query.kind],
		['app', query.app],
		['series', query.series],
		['season', query.season],
		['episode', query.episode],
		['movie', query.movie],
		['q', query.q],
	])
}

/** What the completeness route echoed, by the names its query takes. */
export function completenessEcho(query: CompletenessQuery): ReadonlyMap<string, Echoed> {
	return new Map<string, Echoed>([
		['app', query.app],
		['series', query.series],
		['q', query.q],
		['incomplete', query.incomplete],
		['limit', query.limit],
		['after', query.after],
	])
}

/** What the incidents route echoed, by the names its query takes. */
export function filtersEcho(filters: IncidentFilters): ReadonlyMap<string, Echoed> {
	return new Map<string, Echoed>([
		['status', filters.status],
		['cause', filters.cause],
		['app', filters.app],
		['stage', filters.stage],
		['limit', filters.limit],
	])
}

/**
 * The address of the page after this one: the same path and query, every filter kept, starting
 * after `cursor`. `undefined` on the last page, which has no cursor.
 */
export function nextPageHref(
	path: string,
	query: URLSearchParams,
	cursor: string | null,
): string | undefined {
	if (cursor === null) {
		return undefined
	}

	const next = new URLSearchParams(query)

	next.set('after', cursor)

	return `${path}?${next}`
}

/** How long, in the largest unit that fits: `3 days`, `5 hours`, `12 minutes`. */
export function duration(ms: number): string {
	const minutes = Math.max(Math.floor(ms / 60_000), 1)

	const units: [number, string][] = [
		[24 * 60, 'day'],
		[60, 'hour'],
		[1, 'minute'],
	]

	const [size, unit] = units.find(([one]) => minutes >= one) ?? [1, 'minute']
	const count = Math.floor(minutes / size)

	return `${count} ${unit}${count === 1 ? '' : 's'}`
}
