import { defineStories } from '../../stories/define-stories'
import SelectExample from './select.example.astro'

const { meta, story } = defineStories(SelectExample)

export default meta

export const Default = story({
	title: 'Select',
	description:
		'A native select with a placeholder and one with a chosen option. Saving puts both values in the address.',
})

export const ServerError = story({
	title: 'Server error',
	description: 'An error the server found shows from the first paint, before any script runs.',
	args: { serverError: 'octarr could not reach that app.' },
})

export const Disabled = story({
	title: 'Disabled',
	description: 'Disabled selects dim, leave the tab order and submit nothing.',
	args: { disabled: true },
})
