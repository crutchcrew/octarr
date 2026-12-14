// The server doesn't know the reader's time zone, so a moment is written in UTC and says so. The
// parts are put together here because how the runtime joins them changes with its ICU version.
const moments = new Intl.DateTimeFormat('en', {
	year: 'numeric',
	month: 'short',
	day: 'numeric',
	hour: '2-digit',
	minute: '2-digit',
	hourCycle: 'h23',
	timeZone: 'UTC',
})

/** A moment the engine sent, in Unix milliseconds, as a page writes it: `14 Dec 2026, 09:05 UTC`. */
export function moment(milliseconds: number): string {
	const parts = new Map(
		moments.formatToParts(milliseconds).map((piece) => [piece.type, piece.value] as const),
	)

	function part(type: Intl.DateTimeFormatPartTypes): string {
		return parts.get(type) ?? ''
	}

	return `${part('day')} ${part('month')} ${part('year')}, ${part('hour')}:${part('minute')} UTC`
}

/** The same moment for a `<time datetime>`. */
export function machineMoment(milliseconds: number): string {
	return new Date(milliseconds).toISOString()
}
