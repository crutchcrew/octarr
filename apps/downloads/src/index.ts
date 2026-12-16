import { fileURLToPath } from 'node:url'

import type { AstroIntegration } from 'astro'

/** Registers the bounded Downloads app's routes into the host Astro application. */
export default function downloadsApp(): AstroIntegration {
	return {
		name: '@octarr/downloads',
		hooks: {
			'astro:config:setup': ({ injectRoute }) => {
				injectRoute({
					pattern: '/downloads',
					entrypoint: fileURLToPath(new URL('pages/index.astro', import.meta.url)),
				})
				injectRoute({
					pattern: '/downloads/[client]/[id]',
					entrypoint: fileURLToPath(new URL('pages/[client]/[id].astro', import.meta.url)),
				})
			},
		},
	}
}
