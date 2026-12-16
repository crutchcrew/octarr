import { defineStories } from '../../stories/define-stories'
import EmptyStateExample from './empty-state.example.astro'

const { meta, story } = defineStories(EmptyStateExample)

export default meta

export const Default = story({
	title: 'Empty state',
	description: 'What a list says while it has nothing to show.',
})

export const WithAction = story({
	title: 'With an action',
	description: 'The next step sits under the message.',
	args: { action: true },
})
