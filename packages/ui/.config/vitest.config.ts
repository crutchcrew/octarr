import { defineConfig } from "vitest/config"

export default defineConfig({
	test: {
		environment: "happy-dom",
		exclude: ["src/**/__tests__/**"],
		include: ["src/**/*.spec.{ts,tsx}"],
		setupFiles: ["./tests/setup/testing-library.ts"],
	},
})
