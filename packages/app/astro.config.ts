import { env } from 'node:process'

import node from '@astrojs/node'
import tailwindcss from '@tailwindcss/vite'
import { defineConfig } from 'astro/config'

import { MAX_BODY_BYTES } from './src/server/body-limit'

// `astro dev` is the engine's web process in development (`bun run dev`), on the loopback port
// the engine hands it. A build doesn't read these: `src/start.ts` does.
const host = env.OCTARR_HOST ?? '127.0.0.1'

const port = Number(env.OCTARR_PORT ?? 7576)

export default defineConfig({
	output: 'server',
	adapter: node({ mode: 'standalone', bodySizeLimit: MAX_BODY_BYTES }),
	server: { host, port },
	security: {
		// The engine checks the origin of every write before it gets here, against
		// OCTARR_PUBLIC_ORIGIN when a proxy is in front
		checkOrigin: false,
		csp: {
			directives: [
				"default-src 'self'",
				"img-src 'self' data:",
				"connect-src 'self'",
				"font-src 'self'",
				"frame-ancestors 'none'",
				"object-src 'none'",
				"base-uri 'self'",
				"form-action 'self'",
			],
			scriptDirective: { resources: ["'self'"] },
			// The component SDK adds a style element at run time, which a hash can't cover
			styleDirective: { resources: ["'self'", "'unsafe-inline'"] },
		},
	},
	vite: {
		plugins: [tailwindcss()],
		// Hoisted scripts ship as files, never inline, so the script policy needs no hashes for them
		build: { assetsInlineLimit: 0 },
		// The engine in front forwards no WebSockets, so the page reloads over a socket straight to
		// the development server
		server: { strictPort: true, ws: { clientPort: port } },
	},
})
