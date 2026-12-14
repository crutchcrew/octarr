/** Something on the page whose text goes out of date, like a time that reads "3 minutes ago". */
export interface Ticking {
	/* The moment its text stops being true, as epoch milliseconds. Undefined when it never does. */
	due: number | undefined
	/* Writes the text for `now` and sets `due` to a later moment. */
	tick: (now: number) => void
}

/* A timer can wait no longer than a signed 32-bit count of milliseconds, about 24 days. A day is plenty. */
const LONGEST_WAIT = 86_400_000

const watched = new Set<Ticking>()

let timer: ReturnType<typeof setTimeout> | undefined

function stop(): void {
	clearTimeout(timer)
	timer = undefined
}

/* Writes every text whose moment has passed. */
function run(): void {
	const now = Date.now()

	for (const item of watched) {
		if (item.due !== undefined && item.due <= now) {
			item.tick(now)
		}
	}
}

/*
 * One timer for the page, set to the moment the next text changes. It is a timeout planned again
 * after every run from the clock, not an interval: a late run never moves the ones after it. A
 * hidden page keeps no timer.
 */
function plan(): void {
	stop()

	if (document.visibilityState === 'hidden') {
		return
	}

	let next = Infinity

	for (const item of watched) {
		if (item.due !== undefined && item.due < next) {
			next = item.due
		}
	}

	if (next === Infinity) {
		return
	}

	const wait = Math.min(Math.max(next - Date.now(), 0), LONGEST_WAIT)

	timer = setTimeout(() => {
		run()
		plan()
	}, wait)
}

/* A page that was hidden shows old text: every one is written again as it comes back. */
function onVisibilityChange(): void {
	if (document.visibilityState === 'hidden') {
		stop()

		return
	}

	const now = Date.now()

	for (const item of watched) {
		item.tick(now)
	}

	plan()
}

/**
 * Keeps an item's text true: it is ticked whenever its `due` passes. Call it again after the item
 * changed its own `due`, so the timer is planned again.
 */
export function watch(item: Ticking): void {
	if (watched.size === 0) {
		document.addEventListener('visibilitychange', onVisibilityChange)
	}

	watched.add(item)
	plan()
}

/** Stops ticking an item. The timer goes with the last one. */
export function unwatch(item: Ticking): void {
	watched.delete(item)

	if (watched.size === 0) {
		document.removeEventListener('visibilitychange', onVisibilityChange)
		stop()

		return
	}

	plan()
}
