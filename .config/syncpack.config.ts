import { type RcFile } from "syncpack"

export default {
	source: ["package.json", "apps/*/package.json", "packages/*/package.json"],
	sortFirst: [
		"name",
		"version",
		"packageManager",
		"type",
		"private",
		"description",
		"license",
		"author",
		"main",
		"module",
		"types",
		"exports",
		"files",
		"bin",
		"workspaces",
		"engines",
		"scripts",
		"dependencies",
		"devDependencies",
		"peerDependencies",
		"peerDependenciesMeta",
		"optionalDependencies",
		"publishConfig",
	],
	semverGroups: [
		{
			label:
				"Pin React and TanStack Router to a single exact version across the monorepo (Module Federation shared singletons)",
			dependencyTypes: ["prod", "dev", "peer"],
			dependencies: [
				"react",
				"react-dom",
				"@types/react",
				"@types/react-dom",
				"@tanstack/react-router",
			],
			packages: ["**"],
			range: "",
		},
	],
	versionGroups: [
		{
			label: "Tooling deps intentionally tracking latest are exempt from version matching",
			isIgnored: true,
			specifierTypes: ["latest"],
		},
	],
} satisfies RcFile
