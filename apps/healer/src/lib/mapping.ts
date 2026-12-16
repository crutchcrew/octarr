import type {
	MappingFileView,
	MappingTargetView,
	MappingView,
	Problem,
} from '@octarr/core/api/healer-mapping'
import { field } from '@octarr/core/lib/form'
import { size } from '@octarr/core/server/actions'
import {
	SKIP,
	type MappingFile,
	type MappingFlag,
	type MappingTarget,
	type MappingTier,
} from '@octarr/ui/mapping-table'

import type { MappingSubmission } from '#/server/api'

/** The field names of the mapping form: `target[<file id>]` per file, and the files' print. */
export const FIELD = 'target'

export const FINGERPRINT = 'fingerprint'

const FLAGS: ReadonlySet<string> = new Set<MappingFlag>([
	'sample',
	'extra',
	'truncated',
	'multi-episode',
])

function isFlag(flag: string): flag is MappingFlag {
	return FLAGS.has(flag)
}

function tierOf(tier: number): MappingTier {
	// The engine numbers its tiers 1 to 7; anything else is the least sure of them
	switch (tier) {
		case 1:
		case 2:
		case 3:
		case 4:
		case 5:
		case 6: {
			return tier
		}

		default: {
			return 7
		}
	}
}

/** A length in seconds, as the table shows it: "44 min", "1 h 27 min". */
export function duration(seconds: number): string {
	const minutes = Math.round(seconds / 60)

	if (minutes < 60) {
		return `${Math.max(minutes, 1)} min`
	}

	const rest = minutes % 60

	return rest === 0 ? `${Math.floor(minutes / 60)} h` : `${Math.floor(minutes / 60)} h ${rest} min`
}

/** What the table says of a file's sound, when the engine read it. */
function audioOf(file: MappingFileView): string {
	if (file.audioLanguages.length > 0) {
		return `Audio: ${file.audioLanguages.join(', ')}.`
	}

	if (file.audioTracks === null) {
		return ''
	}

	return `${file.audioTracks} audio track${file.audioTracks === 1 ? '' : 's'}.`
}

/** One file of a review, as the mapping table takes it. */
export function fileOf(file: MappingFileView): MappingFile {
	const note = [file.note ?? '', audioOf(file)].filter((part) => part !== '').join(' ')

	return {
		id: file.id,
		path: file.path,
		size: size(file.size),
		duration: file.durationSeconds === null ? undefined : duration(file.durationSeconds),
		flags: file.flags.filter(isFlag),
		tier: tierOf(file.tier),
		confidence: file.confident ? 'high' : 'low',
		note: note === '' ? undefined : note,
		proposed: file.proposed ?? undefined,
	}
}

/** One target of a review, as the mapping table takes it. */
export function targetOf(target: MappingTargetView): MappingTarget {
	return {
		value: target.value,
		label: target.replaces ? `${target.label} (replaces its file)` : target.label,
		episodes: target.episodes.length > 1 ? target.episodes : undefined,
		group: target.group === '' ? undefined : target.group,
	}
}

/** Whether approving the mapping as proposed would replace a file the library has. */
export function replacesAny(view: MappingView): boolean {
	return view.targets.some((target) => target.replaces)
}

/**
 * The mapping a form sends: one choice per file of the review, and the files' print. A file the
 * form left out is skipped, never guessed.
 */
export function submissionOf(form: FormData, view: MappingView): MappingSubmission {
	const mapping: Record<string, string> = {}

	for (const file of view.files) {
		const chosen = field(form, `${FIELD}[${file.id}]`)

		mapping[file.id] = chosen === '' ? SKIP : chosen
	}

	return { fingerprint: field(form, FINGERPRINT), mapping }
}

/**
 * The view with the choices a refused form sent, so the page shows them again rather than the
 * proposal the owner had changed.
 */
export function withChoices(view: MappingView, submission: MappingSubmission): MappingView {
	return {
		...view,
		files: view.files.map((file) => {
			const chosen = new Map(Object.entries(submission.mapping)).get(file.id)

			return chosen === undefined ? file : { ...file, proposed: chosen === SKIP ? null : chosen }
		}),
	}
}

/** What a problem reads beside the table, naming the file when there is one. */
export function problemMessage(problem: Problem, view: MappingView): string {
	const file = view.files.find((candidate) => candidate.id === problem.file)

	return file === undefined ? problem.message : `${file.path}: ${problem.message}`
}

export { mappingHref, REVIEWED_PLAYBOOK } from '@octarr/core/lib/decisions'
