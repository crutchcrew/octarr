export default {
	version: "0.2",
	language: "en",
	dictionaries: [
		"en_US",
		"companies",
		"softwareTerms",
		"typescript",
		"node",
		"html",
		"css",
		"bash",
		"fonts",
		"filetypes",
		"npm",
		"custom-dictionary",
	],
	dictionaryDefinitions: [
		{
			name: "custom-dictionary",
			path: "cspell.dictionary.txt",
			addWords: true,
		},
	],
	ignorePaths: [".devcontainer/**", "bun.lock", "node_modules/**"],
	flagWords: [],
}
