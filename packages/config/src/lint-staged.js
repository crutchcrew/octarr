/** @type {import('lint-staged').Configuration} */
export default {
	'*.{js,jsx,ts,tsx}': ['oxfmt', 'oxlint --fix'],
	'*.{json,md}': ['oxfmt'],
}
