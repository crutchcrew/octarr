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

/* What the `hello` that opens a stream says: the version as it opened. */
const Hello = v.object({ version: v.number() })

const HelloData = v.pipe(v.string(), v.parseJson(), Hello)

/** Reads the data of a `hello` event. Undefined for anything that is not the contract's shape. */
export function parseHello(data: string): v.InferOutput<typeof Hello> | undefined {
	const hello = v.safeParse(HelloData, data)

	return hello.success ? hello.output : undefined
}

/** Reads the data of a `change` event. Undefined for anything that is not the contract's shape. */
export function parseChange(data: string): v.InferOutput<typeof Change> | undefined {
	const change = v.safeParse(ChangeData, data)

	return change.success ? change.output : undefined
}
