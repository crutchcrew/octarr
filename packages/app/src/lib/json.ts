import * as v from 'valibot'

/** The body of a request a script sent as JSON, or null when it isn't JSON of the expected shape. */
export async function readJson<Schema extends v.GenericSchema>(
	request: Request,
	schema: Schema,
): Promise<v.InferOutput<Schema> | null> {
	try {
		const parsed = v.safeParse(schema, await request.json())

		return parsed.success ? parsed.output : null
	} catch {
		// Not JSON at all
		return null
	}
}

/** Tells a script its request was turned down: the status, and a message it can show as it is. */
export function refused(failure: { status: number; message: string }): Response {
	return Response.json({ message: failure.message }, { status: failure.status })
}

export const SIGNED_OUT = { status: 401, message: 'You are signed out. Sign in and try again.' }

export const MALFORMED = { status: 400, message: "That request isn't one octarr understands." }
