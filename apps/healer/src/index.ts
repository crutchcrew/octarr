import { fileURLToPath } from 'node:url'

import type { AstroIntegration } from 'astro'

const ROUTES: readonly [pattern: string, file: string][] = [
	['/healer', './pages/index.astro'],
	['/healer/aliases', './pages/aliases.astro'],
	['/healer/explain', './pages/explain.astro'],
	['/healer/incidents', './pages/incidents/index.astro'],
	['/healer/incidents/[id]', './pages/incidents/[id].astro'],
	['/healer/library', './pages/library.astro'],
	['/healer/mapping', './pages/mapping/index.astro'],
	['/healer/mapping/[id]', './pages/mapping/[id].astro'],
	['/healer/merges', './pages/merges.astro'],
	['/healer/queue', './pages/queue.astro'],
	['/healer/settings', './pages/settings.astro'],
	['/healer/space', './pages/space.astro'],
	['/healer/timeline', './pages/timeline.astro'],
	['/apps/changes', './pages/changes.astro'],
]

/** Registers the bounded Healer app's routes into the host Astro application. */
export default function healerApp(): AstroIntegration {
	return {
		name: '@octarr/healer',
		hooks: {
			'astro:config:setup': ({ injectRoute }) => {
				for (const [pattern, file] of ROUTES) {
					injectRoute({
						pattern,
						entrypoint: fileURLToPath(new URL(file, import.meta.url)),
					})
				}
			},
		},
	}
}
