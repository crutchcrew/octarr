import type { BadgeVariant } from '@octarr/ui/badge'

import type { ClientHealth, DownloadState, SortKey } from '#/server/engine/api/downloads-transfers'

/** Each state's word on the page and the color it reads in. */
export const STATES: Record<DownloadState, { label: string; variant: BadgeVariant }> = {
	downloading: { label: 'Downloading', variant: 'accent' },
	metadata: { label: 'Fetching metadata', variant: 'info' },
	queued: { label: 'Queued', variant: 'neutral' },
	stalled: { label: 'Stalled', variant: 'warning' },
	checking: { label: 'Checking', variant: 'info' },
	moving: { label: 'Moving', variant: 'info' },
	paused: { label: 'Paused', variant: 'neutral' },
	seeding: { label: 'Seeding', variant: 'success' },
	completed: { label: 'Completed', variant: 'success' },
	error: { label: 'Error', variant: 'destructive' },
	missing_files: { label: 'Missing files', variant: 'destructive' },
	unknown: { label: 'Unknown', variant: 'neutral' },
}

/** Every state, in the order the engine counts them. */
export const STATE_ORDER: readonly DownloadState[] = [
	'downloading',
	'metadata',
	'queued',
	'stalled',
	'checking',
	'moving',
	'paused',
	'seeding',
	'completed',
	'error',
	'missing_files',
	'unknown',
]

/** How a client is doing, as a badge says it. */
export const HEALTH: Record<ClientHealth, { label: string; variant: BadgeVariant }> = {
	ok: { label: 'Answering', variant: 'success' },
	degraded: { label: 'Degraded', variant: 'warning' },
	unreachable: { label: 'Unreachable', variant: 'destructive' },
	unknown: { label: 'Not asked yet', variant: 'neutral' },
}

/** What the list can be sorted by, as the sort control names it. */
export const SORTS: Record<SortKey, string> = {
	name: 'Name',
	client: 'Client',
	state: 'State',
	progress: 'Progress',
	size: 'Size',
	down: 'Download speed',
	up: 'Upload speed',
	eta: 'Time left',
	ratio: 'Ratio',
	added: 'Added',
}

const UNITS = ['B', 'kB', 'MB', 'GB', 'TB', 'PB'] as const

/** "1.5 GB": a size in decimal units, one decimal below ten. */
export function formatBytes(bytes: number | null | undefined): string {
	if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) {
		return '–'
	}

	let value = bytes

	let unit = 0

	while (value >= 1000 && unit < UNITS.length - 1) {
		value /= 1000
		unit += 1
	}

	const digits = unit === 0 || value >= 10 ? 0 : 1

	return `${value.toFixed(digits)} ${UNITS[unit]}`
}

/** "1.5 MB/s", or nothing much for a transfer standing still. */
export function formatRate(bytesPerSecond: number | null | undefined): string {
	if (bytesPerSecond === null || bytesPerSecond === undefined) {
		return '–'
	}

	return bytesPerSecond === 0 ? '0 B/s' : `${formatBytes(bytesPerSecond)}/s`
}

/** A speed limit: none is "No limit". */
export function formatLimit(bytesPerSecond: number | null | undefined): string {
	return bytesPerSecond === null || bytesPerSecond === undefined || bytesPerSecond === 0
		? 'No limit'
		: formatRate(bytesPerSecond)
}

/** "2 h 5 min": the time left, in its two largest units. */
export function formatEta(seconds: number | null | undefined): string {
	if (seconds === null || seconds === undefined || !Number.isFinite(seconds) || seconds < 0) {
		return '–'
	}

	const parts: [number, string][] = [
		[Math.floor(seconds / 86_400), 'd'],
		[Math.floor((seconds % 86_400) / 3600), 'h'],
		[Math.floor((seconds % 3600) / 60), 'min'],
		[Math.floor(seconds % 60), 's'],
	]

	const first = parts.findIndex(([amount]) => amount > 0)

	if (first === -1) {
		return '0 s'
	}

	return parts
		.slice(first, first + 2)
		.flatMap(([amount, unit]) => (amount > 0 ? [`${amount} ${unit}`] : []))
		.join(' ')
}

/** "42%", from 0 to 1, down so that only a whole transfer says 100. */
export function formatPercent(fraction: number): string {
	const percent = Math.floor(Math.min(Math.max(fraction, 0), 1) * 1000) / 10

	return `${Number.isInteger(percent) ? percent : percent.toFixed(1)}%`
}

/** A ratio with two decimals, or a dash where the client has none. */
export function formatRatio(ratio: number | null | undefined): string {
	return ratio === null || ratio === undefined ? '–' : ratio.toFixed(2)
}

/** The page of the list a transfer's detail goes back to, and every link of the list. */
export function listHref(
	query: URLSearchParams,
	changes: Record<string, string | null> = {},
): string {
	const next = new URLSearchParams(query)

	for (const [key, value] of Object.entries(changes)) {
		if (value === null || value === '') {
			next.delete(key)
		} else {
			next.set(key, value)
		}
	}

	const search = next.toString()

	return search === '' ? '/downloads' : `/downloads?${search}`
}

/** The address of one transfer's page. */
export function transferHref(client: string, id: string): string {
	return `/downloads/${encodeURIComponent(client)}/${encodeURIComponent(id)}`
}

/** A transfer's page address, as {@link transferHref} writes it. */
const TRANSFER_PATH = /^\/downloads\/(?<client>[^/]+)\/(?<id>[^/]+)\/?$/u

/**
 * The client and the id a transfer's page is for, out of its address as it came: each segment
 * decoded exactly once, the inverse of {@link transferHref}. An id may hold `/`, `#` or `%`, which
 * the router's own decoding would leave half done. `null` for an address that is not a transfer's
 * page, or whose escapes do not decode.
 */
export function transferRoute(url: URL): { client: string; id: string } | null {
	const segments = TRANSFER_PATH.exec(url.pathname)?.groups

	const client = segments?.client
	const id = segments?.id

	if (client === undefined || id === undefined) {
		return null
	}

	try {
		return { client: decodeURIComponent(client), id: decodeURIComponent(id) }
	} catch {
		return null
	}
}

const FNV_OFFSET = 0xcb_f2_9c_e4_84_22_23_25n

const FNV_PRIME = 0x01_00_00_00_01_b3n

const BITS = 64

/**
 * The topic the engine publishes when one transfer's details change or it goes:
 * `downloads.transfer.t<hash>`, a 64-bit FNV-1a of the client's name and the id, as the engine
 * hashes them. The page watches it, so the engine keeps that transfer fresh while it is open.
 */
export function transferTopic(client: string, id: string): string {
	const bytes = new TextEncoder().encode(`${client}\0${id}`)

	let hash = FNV_OFFSET

	for (const byte of bytes) {
		// oxlint-disable-next-line no-bitwise -- FNV-1a is defined by xor, and the engine hashes the same way
		hash = BigInt.asUintN(BITS, (hash ^ BigInt(byte)) * FNV_PRIME)
	}

	return `downloads.transfer.t${hash.toString(16).padStart(16, '0')}`
}

/** The event stream of a Downloads page: it watches the downloads, and these topics of them. */
export function watchStream(topics: readonly string[] = []): string {
	const query = new URLSearchParams([['watch', 'downloads']])

	for (const topic of topics) {
		query.append('watch', topic)
	}

	return `/api/v1/events?${query.toString()}`
}

/** The names the list's query takes, and nothing else, so a link never carries what the page did not ask. */
export const QUERY_KEYS = ['state', 'client', 'q', 'sort', 'dir', 'page', 'per'] as const

/** The list's query, out of a page's address. */
export function listQuery(url: URL): URLSearchParams {
	const query = new URLSearchParams()

	for (const key of QUERY_KEYS) {
		const value = url.searchParams.get(key)

		if (value !== null && value.trim() !== '') {
			query.set(key, value.trim().slice(0, 200))
		}
	}

	return query
}
