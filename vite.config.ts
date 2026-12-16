import { configs as fmt } from '@configg/bases/oxfmt'
import { antiSlop, bunTest, configs as lint } from '@configg/bases/oxlint'
import { defineConfig } from 'vite-plus'

export default defineConfig({
	// The pre-commit hook (`.vite-hooks/pre-commit`) formats and lints what is staged
	staged: { '*': 'vp check --fix' },
	fmt: {
		...fmt.scripts,
		ignorePatterns: ['bun.lock'],
		// The Astro packages format their markup, and sort Tailwind classes against their own stylesheet
		overrides: [
			{
				files: ['apps/**', 'packages/core/**'],
				options: fmt.client.with({
					astro: true,
					sortTailwindcss: {
						functions: ['cx', 'createVariants'],
						stylesheet: 'packages/core/src/main.css',
					},
				}),
			},
			{
				files: ['packages/ui/**'],
				options: fmt.client.with({
					astro: true,
					sortTailwindcss: {
						functions: ['cx', 'createVariants'],
						stylesheet: 'packages/ui/src/stories/astrobook.css',
					},
				}),
			},
		],
	},
	lint: {
		extends: [lint.client, antiSlop, bunTest],
		// Warnings fail the check too, and per-line suppressions must not outlive the violation they cover
		options: { denyWarnings: true, reportUnusedDisableDirectives: 'error' },
		overrides: [
			// A spec's `describe` holds all its cases
			{
				files: ['**/*.spec.ts'],
				rules: { 'eslint/max-lines-per-function': 'off' },
			},
			{
				// Oxlint lints the frontmatter and `<script>` tags of `.astro` files but not the template, so reads there are invisible to it
				files: ['**/*.astro'],
				globals: { Astro: 'readonly', Fragment: 'readonly' },
				rules: { 'eslint/no-undef': 'error', 'eslint/no-useless-assignment': 'off' },
			},
			// Astro route files take their parameter names (`[id].ts`), and the rule can't be disabled inline
			{ files: ['apps/*/src/pages/**'], rules: { 'unicorn/filename-case': 'off' } },
		],
		rules: {
			// Import Bun's APIs from 'bun', so the code that uses them is visible in imports
			'eslint/no-restricted-globals': [
				'error',
				{
					name: 'Bun',
					message: "Import the API from 'bun' instead (`import { file } from 'bun'`).",
				},
			],
		},
	},
})
