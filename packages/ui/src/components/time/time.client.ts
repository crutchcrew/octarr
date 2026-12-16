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

/* The moment the timer is set for. Without a timer, never. */
let planned = Infinity

function stop(): void {
	clearTimeout(timer)
	timer = undefined
	planned = Infinity
}

/* The moment the next text changes, looking at every one. */
function soonest(): number {
	let next = Infinity

	for (const item of watched) {
		if (item.due !== undefined && item.due < next) {
			next = item.due
		}
	}

	return next
}

/*
 * One timer for the page, set to the moment the next text changes. It is a timeout set again
 * after every run from the clock, not an interval: a late run never moves the ones after it. A
 * hidden page keeps no timer. Every text is looked at only as the timer runs: an item that joins
 * moves the timer if it is due sooner and costs nothing otherwise, so a page full of times does
 * not look at all of them again for each one.
 */
function arm(moment: number): void {
	stop()

	if (moment === Infinity || document.visibilityState === 'hidden') {
		return
	}

	const wait = Math.max(moment - Date.now(), 0)

	planned = moment
	timer = setTimeout(
		() => {
			const now = Date.now()

			for (const item of watched) {
				if (item.due !== undefined && item.due <= now) {
					item.tick(now)
				}
			}

			arm(soonest())
		},
		Math.min(wait, LONGEST_WAIT),
	)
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

	arm(soonest())
}

/**
 * Keeps an item's text true: it is ticked whenever its `due` passes. Call it again after the item
 * changed its own `due`, so the timer is not set for too late.
 */
export function watch(item: Ticking): void {
	if (watched.size === 0) {
		document.addEventListener('visibilitychange', onVisibilityChange)
	}

	watched.add(item)

	if (item.due !== undefined && item.due < planned) {
		arm(item.due)
	}
}

/** Stops ticking an item. The timer goes with the last one. */
export function unwatch(item: Ticking): void {
	watched.delete(item)

	if (watched.size === 0) {
		document.removeEventListener('visibilitychange', onVisibilityChange)
		stop()
	}
}
