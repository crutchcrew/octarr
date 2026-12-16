import { env } from 'node:process'

import node from '@astrojs/node'
import { MAX_BODY_BYTES } from '@octarr/core/server/body-limit'
import downloadsApp from '@octarr/downloads'
import healerApp from '@octarr/healer'
import tailwindcss from '@tailwindcss/vite'
import { defineConfig } from 'astro/config'

// `astro dev` is the engine's web process in development (`bun run dev`), on the loopback port
// the engine hands it. A build doesn't read these: `src/start.ts` does.
const host = env.OCTARR_HOST ?? '127.0.0.1'

const port = Number(env.OCTARR_PORT ?? 7576)

export default defineConfig({
	output: 'server',
	adapter: node({ mode: 'standalone', bodySizeLimit: MAX_BODY_BYTES }),
	integrations: [downloadsApp(), healerApp()],
	server: { host, port },
	security: {
		// The engine checks the origin of every write before it gets here, against
		// OCTARR_PUBLIC_ORIGIN when a proxy is in front
		checkOrigin: false,
		// No policy of the app's own: the engine writes the Content-Security-Policy on every page,
		// with a nonce for that response (`engine/crates/octarr-core/src/server/policy.rs`)
	},
	// Styles ship as files, never inline, so the style policy needs no nonce for them
	build: { inlineStylesheets: 'never' },
	// The toolbar configures itself with an inline script that carries no nonce and changes with the
	// machine, so the development policy would have to allow every inline script to keep it
	devToolbar: { enabled: false },
	vite: {
		plugins: [tailwindcss()],
		// Hoisted scripts ship as files, never inline, so the script policy needs no hashes for them
		build: { assetsInlineLimit: 0 },
		// The engine in front forwards no WebSockets, so the page reloads over a socket straight to
		// the development server
		server: { strictPort: true, ws: { clientPort: port } },
	},
})
