/** @type {import('lint-staged').Configuration} */
export default {
	"*.{js,jsx,ts,tsx}": [
		"oxfmt -c ../.config/oxfmt.config.ts",
		"oxlint -c ../.config/oxlint.config.ts --fix",
	],
	"*.{json,md}": ["oxfmt -c ../.config/oxfmt.config.ts"],
}
