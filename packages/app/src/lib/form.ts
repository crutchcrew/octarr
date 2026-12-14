import * as v from 'valibot'

const text = v.fallback(v.string(), '')

/** A text field of a submitted form, or an empty string when it is missing or a file. */
export function field(form: FormData, name: string): string {
	return v.parse(text, form.get(name))
}
