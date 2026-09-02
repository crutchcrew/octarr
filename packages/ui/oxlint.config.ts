import { configs } from '@octarr/config/oxlint'
import { defineConfig } from 'oxlint'

export default defineConfig({
	...configs.client,
	rules: {
		...configs.client.rules,
		'react/forbid-component-props': [
			'error',
			{
				forbid: [
					{
						allowedFor: [
							/**
							 * `Component` is used for polymorphic components
							 * (e.g const Component = as ?? 'button')
							 */
							'Component',
						],
						propName: 'className',
					},
					'style',
				],
			},
		],
		'react/jsx-props-no-spreading': 'off',
		'react/no-clone-element': 'off',
		'react/no-react-children': 'off',
	},
})
