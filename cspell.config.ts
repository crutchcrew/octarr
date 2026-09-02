export default {
	dictionaries: [
		'en_US',
		'companies',
		'softwareTerms',
		'typescript',
		'node',
		'html',
		'css',
		'bash',
		'fonts',
		'filetypes',
		'npm',
		'custom-dictionary',
	],
	dictionaryDefinitions: [
		{
			name: 'custom-dictionary',
			path: 'cspell.dictionary.txt',
			addWords: true,
		},
	],
	flagWords: [],
	ignorePaths: ['.devcontainer/**', 'bun.lock', 'node_modules/**'],
	language: 'en',
	version: '0.2',
}
