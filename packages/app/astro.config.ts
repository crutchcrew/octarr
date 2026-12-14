import node from '@astrojs/node'
import tailwindcss from '@tailwindcss/vite'
import { defineConfig } from 'astro/config'

import { MAX_BODY_BYTES } from './src/server/body-limit'

export default defineConfig({
	output: 'server',
	adapter: node({ mode: 'standalone', bodySizeLimit: MAX_BODY_BYTES }),
	server: { port: 7575 },
	security: {
		// The middleware checks the origin itself, against OCTARR_PUBLIC_ORIGIN when a proxy is in front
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
	},
})
