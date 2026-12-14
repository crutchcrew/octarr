import * as v from 'valibot'

/*
 * What a `change` event of the page's stream says, as the contract in `live.client.ts` has it,
 * and which regions it is for.
 */

/** Whether a topic a region listens to covers one the server named. */
export function topicMatches(listened: string, changed: string): boolean {
	return changed === listened || changed.startsWith(`${listened}.`)
}

/* What a `change` event says. */
const Change = v.object({ topics: v.array(v.string()), version: v.optional(v.number()) })

/* The event's data is that, written as JSON. */
const ChangeData = v.pipe(v.string(), v.parseJson(), Change)

/** Reads the data of a `change` event. Undefined for anything that is not the contract's shape. */
export function parseChange(data: string): v.InferOutput<typeof Change> | undefined {
	const change = v.safeParse(ChangeData, data)

	return change.success ? change.output : undefined
}
