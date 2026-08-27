import type { OxlintConfig } from "oxlint"

export const configs = {
	client: {
		categories: {
			correctness: "error",
			nursery: "warn",
			pedantic: "warn",
			perf: "error",
			restriction: "error",
			style: "warn",
			suspicious: "warn",
		},
		env: {
			browser: true,
			builtin: true,
		},
		overrides: [
			{
				env: {
					vitest: true,
				},
				files: ["**/*.spec.{ts,tsx}"],
			},
		],
		rules: {
			"func-style": ["error", "declaration"],
			"no-magic-numbers": "off",
			"no-rest-spread-properties": "off",
			"one-var": "off",
			"sort-imports": "off",
			"typescript/prefer-readonly-parameter-types": "off",
		},
	},
	scripts: {
		categories: {
			correctness: "error",
			nursery: "warn",
			pedantic: "warn",
			perf: "error",
			restriction: "error",
			style: "warn",
			suspicious: "warn",
		},
		env: {
			builtin: true,
			node: true,
		},
		rules: {
			"func-style": ["error", "declaration"],
			"no-magic-numbers": "off",
			"no-rest-spread-properties": "off",
			"one-var": "off",
			"sort-imports": "off",
			"typescript/prefer-readonly-parameter-types": "off",
		},
	},
} satisfies Record<string, OxlintConfig>
