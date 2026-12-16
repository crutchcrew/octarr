import type { TransferVerdict, VerdictKind } from '#/server/engine/api/core-verdicts'

import type { Label } from './healer'

/** How each verdict on a transfer reads, and its badge. */
const VERDICTS: Record<VerdictKind, Label> = {
	healthy: { label: 'Healthy', variant: 'success' },
	importing: { label: 'Importing', variant: 'info' },
	superseded: { label: 'Superseded', variant: 'info' },
	orphan: { label: 'Orphan', variant: 'warning' },
	copied: { label: 'Copied', variant: 'warning' },
	slow_swarm: { label: 'Slow swarm', variant: 'warning' },
	dead: { label: 'Dead', variant: 'destructive' },
	fake: { label: 'Fake', variant: 'destructive' },
	blocked_import: { label: 'Import blocked', variant: 'destructive' },
}

/** A verdict as its badge says it. */
export function verdictLabel(kind: VerdictKind): Label {
	return VERDICTS[kind]
}

/**
 * The verdicts worth showing beside each transfer, by its id in lower case. A healthy transfer
 * needs no word: the list already says how it is doing.
 */
export function verdictsById(verdicts: readonly TransferVerdict[]): Map<string, TransferVerdict[]> {
	const byId = new Map<string, TransferVerdict[]>()

	for (const verdict of verdicts) {
		if (verdict.verdict === 'healthy') {
			continue
		}

		const id = verdict.id.toLowerCase()

		byId.set(id, [...(byId.get(id) ?? []), verdict])
	}

	return byId
}

/** The verdicts on one transfer, whatever case its client writes the id in. */
export function verdictsOf(
	byId: ReadonlyMap<string, readonly TransferVerdict[]>,
	id: string,
): readonly TransferVerdict[] {
	return byId.get(id.toLowerCase()) ?? []
}
