import { defineConfig } from 'vite-plus'

// Vite+ caches each task on the files it reads and writes, tracked as it runs
export default defineConfig({
	run: {
		tasks: {
			// The root type check can't read `.astro` files: astro check covers them
			typecheck: { command: 'bun --bun astro check' },
			test: { command: 'bun test src' },
			build: { command: 'bun --bun astro build' },
		},
	},
})
