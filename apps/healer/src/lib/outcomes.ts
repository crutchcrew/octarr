import { type Label, spoken } from './healer'

/** Every stage of a request's way to something playable, in the order it is reached. */
export const STAGE_ORDER = [
	'requested',
	'approved',
	'monitored',
	'grabbed',
	'downloading',
	'imported',
	'in_library',
	'complete',
] as const

/** How each stage of a request reads, and its badge. */
const requestStages = new Map<string, Label>([
	['requested', { label: 'Requested', variant: 'neutral' }],
	['approved', { label: 'Approved', variant: 'info' }],
	['monitored', { label: 'Monitored', variant: 'info' }],
	['grabbed', { label: 'Grabbed', variant: 'accent' }],
	['downloading', { label: 'Downloading', variant: 'accent' }],
	['imported', { label: 'Imported', variant: 'accent' }],
	['in_library', { label: 'In the library', variant: 'success' }],
	['complete', { label: 'Complete', variant: 'success' }],
])

/** The furthest stage a request reached. */
export function requestStage(name: string): Label {
	return requestStages.get(name) ?? { label: spoken(name), variant: 'neutral' }
}

/** A stage of the way, and when the request first reached it: `null` while it has not. */
export interface StageStep {
	stage: string
	at: number | null
}

/**
 * Every stage in order, each with the time the request reached it. A stage the engine names
 * that the page does not know yet comes last, so nothing it says is dropped.
 */
export function steps(reached: readonly { stage: string; at: number }[]): StageStep[] {
	const known: readonly string[] = STAGE_ORDER

	const at = new Map(reached.map((stamp) => [stamp.stage, stamp.at]))

	const extra = reached.filter((stamp) => !known.includes(stamp.stage))

	return [
		...STAGE_ORDER.map((name) => ({ stage: name, at: at.get(name) ?? null })),
		...extra.map((stamp) => ({ stage: stamp.stage, at: stamp.at })),
	]
}

/** How a request that stopped short reads. */
const endings = new Map<string, Label>([
	['declined', { label: 'Declined', variant: 'warning' }],
	['failed', { label: 'Failed', variant: 'destructive' }],
])

/** Why a request stopped short. */
export function ending(name: string): Label {
	return endings.get(name) ?? { label: spoken(name), variant: 'warning' }
}

/** How a prepared merge stands. */
const merges = new Map<string, Label>([
	['prepared', { label: 'Prepared', variant: 'info' }],
	['importing', { label: 'Importing', variant: 'accent' }],
	['retiring', { label: 'Retiring the old entry', variant: 'accent' }],
	['done', { label: 'Done', variant: 'success' }],
	['blocked', { label: 'Blocked', variant: 'warning' }],
])

/** A merge's status. */
export function mergeStatus(name: string): Label {
	return merges.get(name) ?? { label: spoken(name), variant: 'neutral' }
}

/** Why a transfer's space could be given back. */
const reclaims = new Map<string, Label>([
	['orphan', { label: 'Orphan', variant: 'warning' }],
	['superseded', { label: 'Superseded', variant: 'info' }],
])

/** A space candidate's reason. */
export function reclaim(name: string): Label {
	return reclaims.get(name) ?? { label: spoken(name), variant: 'neutral' }
}

/** A count of things with its noun: `1 episode`, `2 episodes`. */
export function counted(count: number, noun: string): string {
	return `${count} ${count === 1 ? noun : `${noun}s`}`
}
