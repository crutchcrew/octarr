import { file, Glob } from 'bun'
import { describe, expect, it } from 'bun:test'
import { join } from 'node:path'

import * as v from 'valibot'

/** The repository's root. */
const root = join(import.meta.dir, '..', '..', '..')

const StringMap = v.record(v.string(), v.string())

const Manifest = v.object({
	dependencies: v.optional(StringMap, {}),
	devDependencies: v.optional(StringMap, {}),
})

/** All internal workspace imports (`@octarr/...`) found in a package's source files. */
async function workspaceImports(dir: string): Promise<{ file: string; specifier: string }[]> {
	const pattern = /(?:from|import)\s+['"](?<spec>@octarr\/[^'"]+)['"]/gu
	const files = [...new Glob('src/**/*.{ts,astro,css}').scanSync({ cwd: join(root, dir) })]

	const perFile = await Promise.all(
		files.map(async (rel) => {
			const text = await file(join(root, dir, rel)).text()
			const matches: { file: string; specifier: string }[] = []

			for (const match of text.matchAll(pattern)) {
				const specifier = match.groups?.spec

				if (specifier !== undefined) {
					matches.push({ file: `${dir}/${rel}`, specifier })
				}
			}

			return matches
		}),
	)

	return perFile.flat()
}

/** All `@octarr/*` dependency names declared in a package's `package.json`. */
async function workspaceDeps(dir: string): Promise<string[]> {
	const raw: unknown = await file(join(root, dir, 'package.json')).json()
	const manifest = v.parse(Manifest, raw)

	return [...Object.keys(manifest.dependencies), ...Object.keys(manifest.devDependencies)].filter(
		(name) => name.startsWith('@octarr/'),
	)
}

describe('workspace app boundaries', () => {
	it('keeps packages/ui free of core and app imports', async () => {
		const deps = await workspaceDeps('packages/ui')
		const imports = await workspaceImports('packages/ui')

		expect(deps).toEqual([])
		expect(imports).toEqual([])
	})

	it('keeps packages/core free of app dependencies and imports', async () => {
		const deps = await workspaceDeps('packages/core')
		const imports = await workspaceImports('packages/core')
		const bad = imports.filter(({ specifier }) => !specifier.startsWith('@octarr/ui'))

		expect(deps).toEqual(['@octarr/ui'])
		expect(bad).toEqual([])
	})

	it('isolates apps/downloads from healer and host', async () => {
		const deps = await workspaceDeps('apps/downloads')
		const imports = await workspaceImports('apps/downloads')

		const bad = imports.filter(
			({ specifier }) =>
				!specifier.startsWith('@octarr/core') && !specifier.startsWith('@octarr/ui'),
		)

		expect(deps.toSorted()).toEqual(['@octarr/core', '@octarr/ui'])
		expect(bad).toEqual([])
	})

	it('isolates apps/healer from downloads and host', async () => {
		const deps = await workspaceDeps('apps/healer')
		const imports = await workspaceImports('apps/healer')

		const bad = imports.filter(
			({ specifier }) =>
				!specifier.startsWith('@octarr/core') && !specifier.startsWith('@octarr/ui'),
		)

		expect(deps.toSorted()).toEqual(['@octarr/core', '@octarr/ui'])
		expect(bad).toEqual([])
	})

	it('mounts feature apps in apps/host only through their integration entrypoints', async () => {
		const imports = await workspaceImports('apps/host')

		const bad = imports.filter(
			({ specifier }) =>
				specifier.startsWith('@octarr/downloads/') ||
				specifier.startsWith('@octarr/healer/') ||
				specifier === '@octarr/downloads' ||
				specifier === '@octarr/healer',
		)

		// Sub-apps are composed in apps/host/astro.config.ts, never imported from host pages or components
		expect(bad).toEqual([])
	})
})
