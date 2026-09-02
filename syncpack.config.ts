import type { RcFile } from 'syncpack'

export default {
	semverGroups: [
		{
			dependencies: [
				'react',
				'react-dom',
				'@types/react',
				'@types/react-dom',
				'@tanstack/react-router',
			],
			dependencyTypes: ['prod', 'dev'],
			label:
				'Pin React and TanStack Router to a single exact version for prod/dev usage (Module Federation shared singletons)',
			packages: ['**'],
			range: '',
		},
	],
	source: ['package.json', 'apps/*/package.json', 'packages/*/package.json'],
	versionGroups: [
		{
			dependencyTypes: ['peer'],
			isIgnored: true,
			label:
				'Peer dependencies declare an accepted range and are not pinned to match prod/dev versions',
			packages: ['**'],
		},
		{
			isIgnored: true,
			label: 'Tooling deps intentionally tracking latest are exempt from version matching',
			specifierTypes: ['latest'],
		},
	],
} satisfies RcFile
