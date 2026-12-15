import type { BadgeVariant } from '@octarr/ui/badge'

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
