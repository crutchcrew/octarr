import type { ActiveAnswer, ActiveTransfer } from '@octarr/core/api/downloads-active'
import type { ContentDownload, ContentStatus } from '@octarr/core/api/healer-content'
import { formatEta, formatPercent, formatRate } from '@octarr/core/lib/format'

/** How far some downloads are together, and how fast they go. */
export interface Flow {
	/** From 0 to 1. */
	progress: number
	/** Bytes per second; `null` when no client told. */
	speed: number | null
	/** Seconds until the last of them is done; `null` when a client can't tell. */
	eta: number | null
	/** Seeds of the one download there is; `null` for several, or when the client has none to tell. */
	seeds: number | null
}

/** The live transfers by the reference a title's downloads name them by. */
export type LiveTransfers = ReadonlyMap<string, ActiveTransfer>

export function liveTransfers(active: ActiveAnswer | null): LiveTransfers {
	return new Map((active?.transfers ?? []).map((transfer) => [transfer.reference, transfer]))
}

function liveOf(download: ContentDownload, live: LiveTransfers): ActiveTransfer | undefined {
	return download.reference === null ? undefined : live.get(download.reference)
}

/**
 * The downloads taken together: what the client says now where it says anything, and what the last
 * pass saw otherwise. `null` when there is nothing to download.
 */
export function flowOf(downloads: readonly ContentDownload[], live: LiveTransfers): Flow | null {
	if (downloads.length === 0) {
		return null
	}

	const parts = downloads.map((download) => {
		const now = liveOf(download, live)

		return {
			now,
			size: now?.size ?? download.size,
			progress: now?.progress ?? download.progress / 1000,
			seeds: now === undefined ? download.seeds : now.seeds,
		}
	})

	const size = parts.reduce((sum, part) => sum + part.size, 0)

	// Before its metadata is there a transfer has no size to weigh it by, so all count the same
	const progress = parts.some((part) => part.size === 0)
		? parts.reduce((sum, part) => sum + part.progress, 0) / parts.length
		: parts.reduce((sum, part) => sum + part.progress * part.size, 0) / size

	const told = parts.flatMap((part) => (part.now === undefined ? [] : [part.now]))
	const waits = parts.filter((part) => part.progress < 1)

	const speed =
		told.length === 0 ? null : told.reduce((sum, transfer) => sum + transfer.downloadSpeed, 0)

	// A client may go on naming a time for a transfer that stands still
	const etas = waits.flatMap(({ now }) =>
		now !== undefined && now.downloadSpeed > 0 ? (now.etaSeconds ?? []) : [],
	)

	return {
		progress,
		speed,
		eta: etas.length > 0 && etas.length === waits.length ? Math.max(...etas) : null,
		seeds: parts.length === 1 ? (parts[0]?.seeds ?? null) : null,
	}
}

/** A flow in words, to be read in a row: "43%", "12 MB/s", "5 min left". */
export function flowWords(flow: Flow): string[] {
	return [
		formatPercent(flow.progress),
		...(flow.speed === null ? [] : [formatRate(flow.speed)]),
		...(flow.eta === null ? [] : [`${formatEta(flow.eta)} left`]),
	]
}

/** How far the ring around a status goes: only what is coming in, or stopped halfway, has one. */
export function ringOf(status: ContentStatus, flow: Flow | null): number | undefined {
	const moving = status === 'downloading' || status === 'stalled'

	return moving && flow !== null && flow.progress < 1 ? flow.progress : undefined
}
