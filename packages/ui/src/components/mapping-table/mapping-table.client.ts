/** The value of the choice that leaves a file out of the import. */
export const SKIP = 'skip'

/** How the mapper found a file's episode, tried in this order (PRD FR-6). */
export type MappingTier = 1 | 2 | 3 | 4 | 5 | 6 | 7

/** What each tier is called where the table shows it. */
export const TIER_NAMES: Record<MappingTier, string> = {
	1: 'Parsed by the app',
	2: 'Episode number in the name',
	3: 'Episode title in the name',
	4: 'Folder index and title',
	5: 'Production code',
	6: 'Similar title',
	7: 'File order',
}

/** What the table marks a file as, beside its name. */
export type MappingFlag = 'sample' | 'extra' | 'truncated' | 'multi-episode'

/** How sure the mapper is: `low` asks the owner to look before approving. */
export type MappingConfidence = 'high' | 'low'

/** An episode, or several, a file can be mapped to. */
export interface MappingTarget {
	/* The value the form sends for it. */
	value: string
	/* What the option reads, like "S01E02 · The Long Way Home". */
	label: string
	/* The episodes it stands for, when not just its value: a multi-episode option lists each. */
	episodes?: string[]
	/* The option group it sits in, like the season. */
	group?: string
}

/** One file of the download, and what the mapper proposed for it. */
export interface MappingFile {
	/* The file's key, unique in the table. It names the form field. */
	id: string
	/* The path inside the download. */
	path: string
	size?: string
	duration?: string
	flags?: MappingFlag[]
	tier: MappingTier
	confidence: MappingConfidence
	/* A warning about the file, in a sentence. */
	note?: string
	/* The value of the target the mapper proposed. Unset, the file is skipped. */
	proposed?: string
}

/** One file's choice, as the page has it now. */
export interface Choice {
	/* The file's own key, unique in the table. */
	id: string
	/* The value chosen now. */
	value: string
	/* The value the server proposed. */
	proposed: string
	/*
	 * The episodes the chosen value stands for: several for a multi-episode file, none for a skip.
	 * Undefined when the option's list of episodes cannot be read.
	 */
	episodes: readonly string[] | undefined
}

/** The counts the summary reads out. */
export interface Summary {
	mapped: number
	skipped: number
	/* Files whose episode another file was given too. */
	conflicts: number
	/* Files whose chosen option lists its episodes in a form that cannot be read. */
	invalid: number
	/* Files whose choice differs from the server's proposal. */
	modified: number
}

/** What the choices add up to. */
export interface Review {
	/* The files whose episodes overlap another file's. */
	conflicts: ReadonlySet<string>
	/* The files whose chosen option lists no episode that can be read. */
	invalid: ReadonlySet<string>
	/* The files whose choice differs from the proposal. */
	dirty: ReadonlySet<string>
	summary: Summary
	/* Whether the mapping may be approved: no overlap, nothing unreadable, one file mapped. */
	approvable: boolean
}

/** Whether a value leaves the file out. An empty value, as from a placeholder, counts as one. */
export function isSkip(value: string): boolean {
	return value === SKIP || value === ''
}

/** An episode id in `data-episodes`: letters, digits and `_ . : -`, as the server writes them. */
export const EPISODE_TOKEN = /^[\w.:-]+$/u

/**
 * The episodes an option stands for. The server lists them, space-separated, in `data-episodes`
 * for an option that covers several. Only an option without that attribute (`null` or undefined)
 * stands for its own value. A list that is there but empty, or holds a token that is no episode
 * id, gives undefined: such an option could stand for anything, so it can never be approved.
 */
export function episodesOf(value: string, listed?: string | null): string[] | undefined {
	if (isSkip(value)) {
		return []
	}

	if (listed === undefined || listed === null) {
		return [value]
	}

	const episodes = listed.split(/\s+/u).filter((episode) => episode !== '')

	if (episodes.length === 0 || !episodes.every((episode) => EPISODE_TOKEN.test(episode))) {
		return undefined
	}

	return [...new Set(episodes)]
}

/**
 * The id of one table on the page. Its selects and their descriptions take theirs from it, so
 * two tables with the same files never share an id.
 */
export function tableId(given?: string): string {
	return given ?? `mapping-table-${crypto.randomUUID().slice(0, 8)}`
}

/** The form field a file's choice is sent as: `target[<file>]` by default. */
export function fieldName(name: string, id: string): string {
	return `${name}[${id}]`
}

/**
 * Adds the choices up. Two files conflict when any episode is chosen for both, so a file mapped
 * to S01E01 conflicts with another mapped to S01E01–E02. A skipped file conflicts with nothing.
 */
export function review(choices: readonly Choice[]): Review {
	const owners = new Map<string, string[]>()
	const dirty = new Set<string>()
	const invalid = new Set<string>()
	let skipped = 0

	for (const choice of choices) {
		if (choice.value !== choice.proposed) {
			dirty.add(choice.id)
		}

		if (choice.episodes === undefined) {
			invalid.add(choice.id)

			continue
		}

		if (choice.episodes.length === 0) {
			skipped += 1
		}

		for (const episode of new Set(choice.episodes)) {
			owners.set(episode, [...(owners.get(episode) ?? []), choice.id])
		}
	}

	const conflicts = new Set([...owners.values()].filter((files) => files.length > 1).flat())
	const mapped = choices.length - skipped - invalid.size

	return {
		conflicts,
		invalid,
		dirty,
		summary: {
			mapped,
			skipped,
			conflicts: conflicts.size,
			invalid: invalid.size,
			modified: dirty.size,
		},
		approvable: conflicts.size === 0 && invalid.size === 0 && mapped > 0,
	}
}

function count(amount: number, one: string, many: string): string {
	return `${amount} ${amount === 1 ? one : many}`
}

/** The summary in words, as the live region reads it out. */
export function describeSummary(summary: Summary): string {
	const counts = [`${summary.mapped} mapped`, `${summary.skipped} skipped`]

	if (summary.conflicts > 0) {
		counts.push(`${summary.conflicts} in conflict`)
	}

	if (summary.invalid > 0) {
		counts.push(`${summary.invalid} unreadable`)
	}

	if (summary.modified > 0) {
		counts.push(`${summary.modified} changed`)
	}

	const line = `${counts.join(', ')}.`

	if (summary.conflicts > 0) {
		return `${line} ${count(summary.conflicts, 'file shares', 'files share')} an episode: choose another episode or skip a file.`
	}

	if (summary.invalid > 0) {
		return `${line} ${count(summary.invalid, 'file has', 'files have')} an episode list that cannot be read: choose another option.`
	}

	if (summary.mapped === 0) {
		return `${line} Map at least one file to approve.`
	}

	return line
}
