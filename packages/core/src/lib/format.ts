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

/** The address of one transfer's page. */
export function transferHref(client: string, id: string): string {
	return `/downloads/${encodeURIComponent(client)}/${encodeURIComponent(id)}`
}
