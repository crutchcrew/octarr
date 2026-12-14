import { defineStories } from '../../stories/define-stories'
import ProgressExample from './progress.example.astro'

const { meta, story } = defineStories(ProgressExample)

export default meta

export const Default = story({
	title: 'Progress',
	description: 'How far a task has come: just started, under way and done.',
})

export const Indeterminate = story({
	title: 'Indeterminate',
	description:
		'A task that is under way, but how far is unknown. The sweep stands still when motion is reduced.',
	args: { indeterminate: true },
})
