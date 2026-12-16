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

/** The address of one transfer's page. */
export function transferHref(client: string, id: string): string {
	return `/downloads/${encodeURIComponent(client)}/${encodeURIComponent(id)}`
}
