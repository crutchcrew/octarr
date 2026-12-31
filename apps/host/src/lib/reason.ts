import type { ContentTitle } from '@octarr/core/api/healer-content'

/**
 * What is wrong with a download in a few words, by the healer's cause: a card has a line for it,
 * which fits some 17 letters, and the title's page the whole sentence. A cause left out here is
 * told by that sentence, cut.
 */
const REASONS = new Map([
	['F-M3', 'Waits for its title'],
	['F-M4', 'Numbering differs'],
	['F-S1', 'Search is late'],
	['F-S6', 'Not recognised'],
	['F-S9', 'Indexer is down'],
	['F-D1', 'None good enough'],
	['F-D6', 'Keeps coming back'],
	['F-Q1', 'No seeds'],
	['F-Q2', 'No metadata'],
	['F-Q3', 'Waits for a slot'],
	['F-Q4', 'Failed in client'],
	['F-Q5', 'Port is closed'],
	['F-Q7', 'Client is offline'],
	['F-Q9', 'Gone from client'],
	['F-Q10', 'Low disk space'],
	['F-Q12', 'Access refused'],
	['F-Q13', 'Very slow'],
	['F-I0', 'Not imported'],
	['F-I1', 'Dangerous file'],
	['F-I2', 'Unreadable names'],
	['F-I3', 'Disc folder'],
	['F-I4', 'Episodes missing'],
	['F-I5', 'Nothing new in it'],
	['F-I6', 'Unknown title'],
	['F-I7', 'Import by hand'],
	['F-I8', 'Partly not needed'],
	['F-I9', 'Needs unpacking'],
	['F-I10', 'Spans seasons'],
	['F-I11', 'Wrong episodes'],
	['F-I12', "Can't be imported"],
	['F-I14', 'Has samples'],
	['F-I15', 'Several episodes'],
	['F-I17', 'Damaged file'],
	['F-X0', 'Unknown cause'],
])

/** What is wrong with a title, for its card. */
export interface TitleReason {
	/** The first reason, in a few words. */
	text: string
	/** How many other reasons there are. */
	others: number
}

/** Each download's own reason, the same one once; the healer's word where none has any. */
export function reasonOf(title: ContentTitle): TitleReason | null {
	const reasons = title.downloads.flatMap(({ cause, problem, messages }) =>
		[REASONS.get(cause ?? '') ?? problem, ...messages].filter((line) => line !== null).slice(0, 1),
	)

	const [
		text = title.issues > 0 ? (REASONS.get(title.cause ?? '') ?? title.note) : null,
		...others
	] = new Set(reasons)

	return text === null ? null : { text, others: others.length }
}
