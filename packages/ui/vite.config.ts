import { defineConfig } from 'vite-plus'

// Vite+ caches each task on the files it reads and writes, tracked as it runs
export default defineConfig({
	run: {
		tasks: {
			typecheck: { command: 'bun --bun tsc --noEmit' },
			test: { command: 'bun test' },
		},
	},
})
