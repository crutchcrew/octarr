import { file, Transpiler } from 'bun'
import { describe, expect, it } from 'bun:test'
import { dirname, join, relative } from 'node:path'

const app = join(import.meta.dir, '..')

/** The modules of the app's own that the module at `path` imports, as absolute paths. */
async function importsOf(path: string, transpiler: Transpiler): Promise<string[]> {
	const imports = transpiler.scanImports(await file(path).text())

	// Packages come from the image's install; only relative imports are the app's own
	return imports
		.map((imported) => imported.path)
		.filter((imported) => imported.startsWith('.'))
		.map((imported) => join(dirname(path), imported.endsWith('.ts') ? imported : `${imported}.ts`))
}

/** The app's own modules `entry` loads, itself included, as paths from the app package. */
async function ownModules(entry: string): Promise<string[]> {
	const transpiler = new Transpiler({ loader: 'ts' })
	const seen = new Set<string>([entry])
	let level = [entry]

	// One level of imports at a time, each level's files read together
	while (level.length > 0) {
		// oxlint-disable-next-line no-await-in-loop -- Each level is known only once the one before it is read
		const found = await Promise.all(level.map(async (path) => importsOf(path, transpiler)))

		level = [...new Set(found.flat())].filter((path) => !seen.has(path))

		for (const path of level) {
			seen.add(path)
		}
	}

	return [...seen].map((path) => relative(app, path)).toSorted()
}

describe('the start wrapper in the image', () => {
	it('has every module of the app it imports copied in by the Dockerfile', async () => {
		const dockerfile = await file(join(app, '..', '..', 'Dockerfile')).text()

		const copied = [...dockerfile.matchAll(/^COPY packages\/app\/(?<source>src\/\S+\.ts) /gmu)]
			.map((match) => match.groups?.source ?? '')
			.toSorted()

		const imported = await ownModules(join(app, 'src', 'start.ts'))

		expect(copied).toEqual(imported)
	})
})
