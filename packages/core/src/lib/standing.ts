import type { BadgeVariant } from '@octarr/ui/badge'

/** How a page says one of the engine's words, and the badge it gets. */
export interface Label {
	label: string
	variant: BadgeVariant
}

/** A form read into what it asks, or the words for one that asks for nothing. */
export type Asked<T> = { ok: true; value: T } | { ok: false; message: string }

/** A word the engine writes in snake case, as a page says it: `no_metadata` is "No metadata". */
export function spoken(word: string): string {
	const words = word.replaceAll('_', ' ').trim()

	return `${words.charAt(0).toUpperCase()}${words.slice(1)}`
}

/** How a restore or a control stands, and the badge it gets. */
const standings = new Map<string, { label: string; variant: BadgeVariant }>([
	['observed', { label: 'Observed only', variant: 'neutral' }],
	['waiting_for_owner', { label: 'Waiting for the owner', variant: 'warning' }],
	['restored', { label: 'Put back', variant: 'success' }],
	['already_done', { label: 'Already as it was', variant: 'success' }],
	['blocked', { label: 'Blocked', variant: 'warning' }],
	['refused', { label: 'Refused', variant: 'destructive' }],
	['failed', { label: 'Failed', variant: 'destructive' }],
	['unverified', { label: 'Not confirmed yet', variant: 'warning' }],
	['escalated', { label: 'Handed to the owner', variant: 'warning' }],
	['declined', { label: 'Turned down', variant: 'neutral' }],
	['in_progress', { label: 'On its way', variant: 'info' }],
	['undone', { label: 'Undone', variant: 'neutral' }],
])

/** The standings after which a restore may be asked for again: nothing was put back. */
const RETRYABLE = new Set(['failed', 'refused', 'blocked', 'observed', 'declined', 'undone'])

/** Whether a restore that came to `status`, or was never asked for, may be asked for now. */
export function mayRestore(status: string | null): boolean {
	return status === null || RETRYABLE.has(status)
}

/** A restore's or control's standing as the page says it. */
export function standing(status: string): { label: string; variant: BadgeVariant } {
	return standings.get(status) ?? { label: spoken(status), variant: 'neutral' }
}

/** Unix seconds as the epoch milliseconds the time element reads. */
export function epoch(seconds: number | null): number | null {
	return seconds === null ? null : seconds * 1000
}
