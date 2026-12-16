import { describe, expect, it } from 'bun:test'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

const components = join(import.meta.dirname, 'components')

function read(folder: string, file: string): string {
	return readFileSync(join(components, folder, file), 'utf8')
}

function filesOf(folder: string): string[] {
	return readdirSync(join(components, folder))
}

const folders = readdirSync(components, { withFileTypes: true })
	.filter((entry) => entry.isDirectory())
	.map((entry) => entry.name)

const palette =
	/\b(?:bg|text|border|ring|fill|stroke|from|via|to|outline|shadow|decoration|divide|placeholder|caret)-(?:white|black|slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)\b/u

/* Astro writes `false` on a custom element as the string "false", which the SDK reads as a value. */
const booleans = [
	'disabled',
	'required',
	'invalid',
	'hidden',
	'checked',
	'default-checked',
	'read-only',
	'readonly',
]

/* The boolean attributes of SDK elements that would be written as "false": `{name}` or `name={x}`. */
function bareBooleans(code: string): string[] {
	return [...code.matchAll(/<ui-[\w-]+(?<attributes>[^>]*)>/gu)].flatMap((tag) => {
		const attributes = tag.groups?.attributes ?? ''

		return booleans.filter((name) => {
			const shorthand = new RegExp(`\\s\\{${name}\\}`, 'u').test(attributes)
			const value = new RegExp(`\\s${name}=\\{(?<expression>[^}]*)\\}`, 'u').exec(attributes)

			return (
				shorthand || (value !== null && !(value.groups?.expression ?? '').endsWith('|| undefined'))
			)
		})
	})
}

describe('@octarr/ui conventions', () => {
	it.each(folders)('%s has an index, one example and one stories file', (folder) => {
		const files = filesOf(folder)

		expect(files).toContain('index.ts')
		expect(files.filter((file) => file.endsWith('.example.astro'))).toHaveLength(1)
		expect(files.filter((file) => file.endsWith('.stories.ts'))).toHaveLength(1)
	})

	it.each(folders)('%s/index.ts only re-exports', (folder) => {
		const statements = read(folder, 'index.ts')
			.split('\n\n')
			.map((statement) => statement.replaceAll(/\s+/gu, ' ').trim())
			.filter((statement) => statement !== '')

		for (const statement of statements) {
			expect(statement).toMatch(/^export (?:type )?\{ [^}]+ \} from '\.\/[\w.-]+'$/u)
		}
	})

	it.each(folders)('%s imports other folders through their index', (folder) => {
		for (const file of filesOf(folder)) {
			for (const match of read(folder, file).matchAll(/from '(?<path>\.\.\/[^']+)'/gu)) {
				expect(match.groups?.path).toMatch(/^\.\.\/[\w-]+$|^\.\.\/\.\.\/(?:lib|stories)\//u)
			}
		}
	})

	it.each(folders)('%s uses only the theme palette', (folder) => {
		for (const file of filesOf(folder)) {
			expect(read(folder, file)).not.toMatch(palette)
		}
	})

	it.each(folders)('%s writes no HTML comment, which Astro would send to the browser', (folder) => {
		for (const file of filesOf(folder).filter((name) => name.endsWith('.astro'))) {
			expect(read(folder, file)).not.toContain('<!--')
		}
	})

	it.each(folders)('%s passes no bare boolean to an SDK element', (folder) => {
		for (const file of filesOf(folder).filter((name) => name.endsWith('.astro'))) {
			expect(bareBooleans(read(folder, file))).toEqual([])
		}
	})

	it('catches a bare boolean next to a guarded one', () => {
		const code = '<ui-tabs-tab disabled={disabled} required={required || undefined}>'

		expect(bareBooleans(code)).toEqual(['disabled'])
		expect(bareBooleans('<ui-field {invalid}>')).toEqual(['invalid'])
		expect(bareBooleans('<ui-input {readonly}>')).toEqual(['readonly'])
		expect(bareBooleans('<ui-field invalid={invalid || undefined}>')).toEqual([])
	})
})
