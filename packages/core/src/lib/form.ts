import * as v from 'valibot'

const text = v.fallback(v.string(), '')

/** A text field of a submitted form, or an empty string when it is missing or a file. */
export function field(form: FormData, name: string): string {
	return v.parse(text, form.get(name))
}

const texts = v.array(text)

/**
 * Every value of a field that may come more than once, like checkboxes of one name. A file, or an
 * empty value, counts as none.
 */
export function fields(form: FormData, name: string): string[] {
	return v.parse(texts, form.getAll(name)).filter((value) => value !== '')
}
