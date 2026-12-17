import type { Waits } from '@octarr/core/api/healer-preferences'
import { field } from '@octarr/core/lib/form'
import type { Asked } from '@octarr/core/lib/standing'

/** One wait of the settings form: what it is called and what it means for a library. */
export interface WaitField {
	name: keyof Waits
	label: string
	hint: string
}

/** The waits in the order something moves from wanted to watchable. */
export const WAITS: readonly WaitField[] = [
	{
		name: 'firstSearch',
		label: 'First search',
		hint: 'After an episode airs or a movie is released, how long until it should have been searched for.',
	},
	{
		name: 'backlogSearch',
		label: 'Searching again',
		hint: 'How long between searches for something older that still has no release.',
	},
	{
		name: 'metadata',
		label: 'Download starting',
		hint: 'How long a new download may take to get its details from the swarm.',
	},
	{
		name: 'stalled',
		label: 'Stalled download',
		hint: 'How long a download with no seeds may go without progress.',
	},
	{
		name: 'import',
		label: 'Import',
		hint: 'How long a finished download may wait before Sonarr or Radarr imports it.',
	},
	{
		name: 'mediaServer',
		label: 'Media server',
		hint: 'How long an imported file may take to show up on the media server.',
	},
	{
		name: 'fileCheck',
		label: 'File check',
		hint: 'How long a file may fail its check of audio and video before it is raised.',
	},
	{
		name: 'subtitles',
		label: 'Subtitles',
		hint: 'How long a file may go without the subtitles it should have.',
	},
]

/** The units the form offers, each in minutes, the largest first. */
export const UNITS = [
	{ id: 'days', label: 'days', minutes: 24 * 60 },
	{ id: 'hours', label: 'hours', minutes: 60 },
	{ id: 'minutes', label: 'minutes', minutes: 1 },
] as const

/** A wait as the form shows it: a whole number of the largest unit that divides it. */
export function shown(minutes: number): { value: number; unit: (typeof UNITS)[number]['id'] } {
	const unit = UNITS.find((one) => minutes >= one.minutes && minutes % one.minutes === 0)

	return unit === undefined
		? { value: minutes, unit: 'minutes' }
		: { value: minutes / unit.minutes, unit: unit.id }
}

/** A wait in words: `6 hours`, `1 day`. */
export function spokenWait(minutes: number): string {
	const { value, unit } = shown(minutes)
	const label = UNITS.find((one) => one.id === unit)?.label ?? 'minutes'

	return `${value} ${value === 1 ? label.slice(0, -1) : label}`
}

/** The longest wait the form takes: beyond it nothing would ever be called a problem. */
const LONGEST = 30 * 24 * 60

/**
 * The waits a posted form asks for, in minutes, or the first field that is not a wait. The engine
 * checks them again; this only says which field to fix in words a person reads.
 */
export function waitsOf(form: FormData): Asked<Waits> {
	const waits: Partial<Waits> = {}

	for (const wait of WAITS) {
		const value = Number(field(form, wait.name))
		const unit = UNITS.find((one) => one.id === field(form, `${wait.name}Unit`))

		if (unit === undefined || !Number.isSafeInteger(value) || value < 1) {
			return { ok: false, message: `${wait.label}: enter a whole number above zero.` }
		}

		if (value * unit.minutes > LONGEST) {
			return { ok: false, message: `${wait.label}: at most 30 days.` }
		}

		waits[wait.name] = value * unit.minutes
	}

	// SAFETY: the loop above set every name of `WAITS`, which are the keys of `Waits`
	// oxlint-disable-next-line typescript/no-unsafe-type-assertion -- Every key was set above
	return { ok: true, value: waits as Waits }
}
