import type { QueueRow } from '@octarr/core/api/healer-queue'

import { type Label, permille, spoken } from './healer'

/** One thing an app said about a download, and how many times it said it. */
export interface Said {
	text: string
	count: number
}

/**
 * What the app said, each message once with how often it came, the most repeated first. A season
 * pack gets the same line for every file, and seventy copies of it bury the one that differs.
 */
export function collapse(messages: readonly string[]): Said[] {
	const counts = new Map<string, number>()

	for (const message of messages) {
		const text = message.trim()

		if (text !== '') {
			counts.set(text, (counts.get(text) ?? 0) + 1)
		}
	}

	return [...counts].map(([text, count]) => ({ text, count })).toSorted((a, b) => b.count - a.count)
}

/** Where the app has a download, by the app's own word with its case and separators dropped. */
const tracked = new Map<string, Label>([
	['downloading', { label: 'Downloading', variant: 'info' }],
	['importpending', { label: 'Waiting to import', variant: 'info' }],
	['importblocked', { label: 'Import blocked', variant: 'destructive' }],
	['importing', { label: 'Importing', variant: 'accent' }],
	['imported', { label: 'Imported', variant: 'success' }],
	['failedpending', { label: 'Failing', variant: 'warning' }],
	['failed', { label: 'Failed', variant: 'destructive' }],
	['ignored', { label: 'Ignored', variant: 'neutral' }],
])

/** The one status a queue row shows: what the app is doing with the download now. */
export function rowStatus(row: QueueRow): Label {
	if (row.link === 'ghost') {
		return { label: 'Download is gone', variant: 'destructive' }
	}

	if (row.unknownSeries) {
		return { label: 'Not in the library', variant: 'warning' }
	}

	const known = tracked.get(row.trackedState.toLowerCase().replaceAll(/[^a-z]/gu, ''))

	if (known === undefined) {
		return { label: spoken(row.trackedState), variant: 'neutral' }
	}

	// The app says "downloading" for a download it only waits on: the client knows how far it is
	if (known.label === 'Downloading' && row.transfer !== null) {
		return { label: `Downloading ${permille(row.transfer.progress)}`, variant: 'info' }
	}

	return known
}

/** Whether a queue row is one a person should look at: the rest only wait their turn. */
export function stuck(row: QueueRow): boolean {
	return (
		row.cause !== null ||
		row.incidentId !== null ||
		row.link === 'ghost' ||
		row.unknownSeries ||
		['destructive', 'warning'].includes(rowStatus(row).variant)
	)
}

/** One download as the queue page shows it. */
export interface Download {
	/** The row that speaks for it: the one a person should look at, when there is one. */
	row: QueueRow
	/** The other rows of the same transfer. */
	rest: QueueRow[]
}

/**
 * The rows as downloads. A season pack is one transfer with a queue row for every episode, and it
 * is one download, not twenty. A row no transfer is joined to stays a download of its own.
 */
export function downloads(rows: readonly QueueRow[]): Download[] {
	const byTransfer = new Map<string, QueueRow[]>()
	const groups: QueueRow[][] = []

	for (const row of rows) {
		const key = row.transfer === null ? null : `${row.app}\n${row.transfer.reference}`
		const group = key === null ? undefined : byTransfer.get(key)

		if (group === undefined) {
			const started = [row]

			groups.push(started)

			if (key !== null) {
				byTransfer.set(key, started)
			}
		} else {
			group.push(row)
		}
	}

	return groups.map((group) => {
		// A group is started with its first row, so it is never empty
		const row = group.find((one) => stuck(one)) ?? group[0]

		return { row, rest: group.filter((one) => one !== row) }
	})
}

/**
 * The page of a download in Downloads, by a reference that holds nothing of its hash: the hash is
 * hidden wherever the healer writes it.
 */
export function transferHref(reference: string): string {
	return `/downloads?${new URLSearchParams({ reference })}`
}
