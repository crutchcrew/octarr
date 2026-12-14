import { file, resolveSync, Transpiler } from 'bun'
import { describe, expect, it } from 'bun:test'
import { dirname, join, posix, relative } from 'node:path'

/** The repository's root, which the Dockerfile's sources are relative to. */
const root = join(import.meta.dir, '..', '..', '..')

/** The start wrapper the engine runs, as it is in the repository. */
const entry = join(root, 'packages', 'app', 'src', 'start.ts')

/** The line that copies the one module `server/engine.ts` imports, which the mutations move. */
const ANSWERS = 'COPY packages/app/src/server/engine-answers.ts ./src/server/engine-answers.ts\n'

/** Said of a module that is not where Bun will look for it. */
const MISSING =
	'packages/app/src/server/engine-answers.ts must be copied to /app/packages/app/src/server/engine-answers.ts'

/** Each instruction of a Dockerfile on one line: continuations joined, comments dropped. */
function instructions(dockerfile: string): string[] {
	return dockerfile
		.replaceAll('\\\n', ' ')
		.split('\n')
		.map((line) => line.trim())
		.filter((line) => line !== '' && !line.startsWith('#'))
}

/** Where one `COPY` of the repository puts each of its sources, image path to source. */
function copied(words: string[], workdir: string): [string, string][] {
	// A copy from another stage brings nothing of the repository
	if (words.some((word) => word.startsWith('--from='))) {
		return []
	}

	const operands = words.filter((word) => !word.startsWith('--'))
	const destination = operands.at(-1) ?? ''
	const sources = operands.slice(0, -1)
	const intoDirectory = sources.length > 1 || destination.endsWith('/')

	return sources.map((source) => [
		intoDirectory
			? posix.join(posix.resolve(workdir, destination), posix.basename(source))
			: posix.resolve(workdir, destination),
		source,
	])
}

/** What the final stage of a Dockerfile puts into the image. */
interface RuntimeStage {
	/* Image path to repository path, for every file copied from the repository. */
	copies: Map<string, string>
	/* `OCTARR_WEB_DIR`: where the engine runs `bun src/start.ts`. */
	webDir: string
}

/**
 * What the final stage of `dockerfile` copies from the repository, image path to repository
 * path, and where the engine runs the web process (`OCTARR_WEB_DIR`). A build stage's copies
 * never reach the image.
 */
function runtimeStage(dockerfile: string): RuntimeStage {
	const all = instructions(dockerfile)
	const stage = all.slice(all.findLastIndex((line) => /^FROM\s/iu.test(line)) + 1)
	const copies = new Map<string, string>()
	let workdir = '/'
	let webDir = ''

	for (const line of stage) {
		const [instruction = '', ...words] = line.split(/\s+/u)
		const kind = instruction.toUpperCase()

		if (kind === 'WORKDIR') {
			workdir = posix.resolve(workdir, words[0] ?? '')
		} else if (kind === 'ENV') {
			webDir = /^OCTARR_WEB_DIR=(?<dir>\S+)$/u.exec(words.join(' '))?.groups?.dir ?? webDir
		} else if (kind === 'COPY') {
			for (const [target, source] of copied(words, workdir)) {
				copies.set(target, source)
			}
		}
	}

	return { copies, webDir }
}

/** The app's own modules `start` loads, itself included, as Bun resolves them. */
async function ownModules(start: string): Promise<string[]> {
	const transpiler = new Transpiler({ loader: 'ts' })
	const seen = new Set<string>([start])
	let level = [start]

	// One level of imports at a time, each level's files read together
	while (level.length > 0) {
		// oxlint-disable-next-line no-await-in-loop -- Each level is known only once the one before it is read
		const found = await Promise.all(
			level.map(async (path) =>
				transpiler
					.scanImports(await file(path).text())
					// Packages come from the image's install; only relative imports are the app's own
					.filter((imported) => imported.path.startsWith('.'))
					.map((imported) => resolveSync(imported.path, dirname(path))),
			),
		)

		level = [...new Set(found.flat())].filter((path) => !seen.has(path))

		for (const path of level) {
			seen.add(path)
		}
	}

	return [...seen]
}

/**
 * What is wrong with how `dockerfile` puts the start wrapper and what it loads into the image.
 * Each module must be copied from where it is to the path Bun reaches from the wrapper the
 * engine runs, in `OCTARR_WEB_DIR`, and nothing else of the app's source may be copied.
 */
async function problems(dockerfile: string): Promise<string[]> {
	const { copies, webDir } = runtimeStage(dockerfile)
	const started = posix.join(webDir, 'src', 'start.ts')

	const modules = await ownModules(entry)

	const wanted = new Map(
		modules.map((module) => [
			posix.join(posix.dirname(started), relative(dirname(entry), module)),
			relative(root, module),
		]),
	)

	const missing = [...wanted].flatMap(([target, source]) =>
		copies.get(target) === source ? [] : [`${source} must be copied to ${target}`],
	)

	const stray = [...copies].flatMap(([target, source]) =>
		source.startsWith('packages/app/src/') && !wanted.has(target)
			? [`${source} is copied to ${target}, where nothing loads it`]
			: [],
	)

	return [...missing, ...stray]
}

async function readDockerfile(): Promise<string> {
	return file(join(root, 'Dockerfile')).text()
}

describe('the start wrapper in the image', () => {
	it('has every module of the app it loads copied to where Bun looks for it', async () => {
		const text = await readDockerfile()

		const found = await problems(text)

		expect(found).toEqual([])
	})

	it('counts a module copied in a build stage as missing from the image', async () => {
		const text = await readDockerfile()

		const moved = text
			.replace(ANSWERS, '')
			.replace(/^(?<from>FROM .* AS build\n)/mu, `$<from>${ANSWERS}`)

		const found = await problems(moved)

		expect(moved).not.toBe(text)
		expect(found).toEqual([MISSING])
	})

	it('counts a module copied to another place as missing, and the copy as stray', async () => {
		const text = await readDockerfile()
		const misplaced = text.replace(ANSWERS, ANSWERS.replace(/ \S+\n$/u, ' ./misplaced.ts\n'))

		const found = await problems(misplaced)

		expect(misplaced).not.toBe(text)
		expect(found).toEqual([
			MISSING,
			'packages/app/src/server/engine-answers.ts is copied to /app/packages/app/misplaced.ts, where nothing loads it',
		])
	})
})
