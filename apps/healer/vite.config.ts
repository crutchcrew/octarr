import { defineConfig } from 'vite-plus'

export default defineConfig({
	run: {
		tasks: {
			typecheck: { command: 'bun --bun astro check' },
			test: { command: 'bun test src' },
		},
	},
})
