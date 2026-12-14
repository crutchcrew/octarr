import { file, Glob, resolveSync, Transpiler } from 'bun'
import { describe, expect, it } from 'bun:test'
import { statSync } from 'node:fs'
import { dirname, join, posix, relative } from 'node:path'

/** The repository's root, which the Dockerfile's sources are relative to. */
const root = join(import.meta.dir, '..', '..', '..')

/** The start wrapper the engine runs, as it is in the repository. */
const entry = join(root, 'packages', 'app', 'src', 'start.ts')

/** The line that copies the one module `server/engine.ts` imports, which the mutations move. */
const ANSWERS = 'COPY packages/app/src/server/engine-answers.ts ./src/server/engine-answers.ts\n'

/** The app's source, as the Dockerfile names paths: from the repository's root. */
const APP_SOURCE = 'packages/app/src'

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

/**
 * A `COPY` source as a path from the build context's root, which `.` stands for. Docker reads a
 * source with a leading slash, or one that climbs out with `..`, inside the context all the same.
 */
function inContext(source: string): string {
	return posix.relative('/', posix.resolve('/', source)) || '.'
}

/** Whether `path` is `parent` or lies inside it; both from the repository's root. */
function within(path: string, parent: string): boolean {
	return parent === '.' || path === parent || path.startsWith(`${parent}/`)
}

/**
 * Where a directory `source` puts the app's source files it holds, when it is copied to
 * `target`: the directory's contents land in the target, as Docker copies them. Only the files
 * under the app's source are listed, so the repository's root doesn't walk its dependencies.
 */
function copiedDirectory(source: string, target: string): [string, string][] {
	const scanned = within(source, APP_SOURCE) ? source : APP_SOURCE

	// A directory that neither holds the app's source nor lies inside it copies none of it
	if (!within(scanned, source)) {
		return []
	}

	return [...new Glob('**/*').scanSync({ cwd: join(root, scanned), dot: true })].map((found) => {
		const path = posix.join(scanned, found)

		return [posix.join(target, posix.relative(source, path)), path]
	})
}

/** Where one `COPY` of the repository puts each file, image path to repository path. */
function copied(words: string[], workdir: string): [string, string][] {
	// A copy from another stage brings nothing of the repository
	if (words.some((word) => word.startsWith('--from='))) {
		return []
	}

	const operands = words.filter((word) => !word.startsWith('--'))
	const destination = operands.at(-1) ?? ''
	const sources = operands.slice(0, -1).map((source) => inContext(source))
	const intoDirectory = sources.length > 1 || destination.endsWith('/')

	return sources.flatMap((source): [string, string][] => {
		if (statSync(join(root, source), { throwIfNoEntry: false })?.isDirectory() === true) {
			return copiedDirectory(source, posix.resolve(workdir, destination))
		}

		return [
			[
				intoDirectory
					? posix.join(posix.resolve(workdir, destination), posix.basename(source))
					: posix.resolve(workdir, destination),
				source,
			],
		]
	})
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
		within(source, APP_SOURCE) && !wanted.has(target)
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

	it('counts the app’s source copied as a directory as stray', async () => {
		const text = await readDockerfile()
		const added = text.replace(ANSWERS, `${ANSWERS}COPY packages/app/src ./extra-src\n`)

		const found = await problems(added)

		expect(added).not.toBe(text)
		expect(found).toContain(
			'packages/app/src/start.ts is copied to /app/packages/app/extra-src/start.ts, where nothing loads it',
		)
		expect(found).toContain(
			'packages/app/src/server/engine.ts is copied to /app/packages/app/extra-src/server/engine.ts, where nothing loads it',
		)
	})

	it('counts what a parent directory brings of the app’s source as stray', async () => {
		const text = await readDockerfile()
		const added = text.replace(ANSWERS, `${ANSWERS}COPY packages/app ./\nCOPY . /repository/\n`)

		const found = await problems(added)

		expect(added).not.toBe(text)
		expect(found).toContain(
			'packages/app/src/pages/index.astro is copied to /app/packages/app/src/pages/index.astro, where nothing loads it',
		)
		expect(found).toContain(
			'packages/app/src/start.ts is copied to /repository/packages/app/src/start.ts, where nothing loads it',
		)
		expect(found).not.toContain(
			'packages/app/src/start.ts is copied to /app/packages/app/src/start.ts, where nothing loads it',
		)
	})

	it('reads a source with a leading slash from the build context, as Docker does', async () => {
		const text = await readDockerfile()
		const slashed = text.replace(ANSWERS, ANSWERS.replace('COPY packages/', 'COPY /packages/'))

		const added = text.replace(
			ANSWERS,
			`${ANSWERS}COPY /packages/app/src ./extra-src\nCOPY / /repository/\nCOPY /packages/app/src/server/engine.ts ./misplaced.ts\n`,
		)

		const kept = await problems(slashed)
		const found = await problems(added)

		expect(slashed).not.toBe(text)
		expect(kept).toEqual([])
		expect(found).toContain(
			'packages/app/src/start.ts is copied to /app/packages/app/extra-src/start.ts, where nothing loads it',
		)
		expect(found).toContain(
			'packages/app/src/start.ts is copied to /repository/packages/app/src/start.ts, where nothing loads it',
		)
		expect(found).toContain(
			'packages/app/src/server/engine.ts is copied to /app/packages/app/misplaced.ts, where nothing loads it',
		)
	})
})
