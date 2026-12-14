import { defineStories } from '../../stories/define-stories'
import TimeExample from './time.example.astro'

const { meta, story } = defineStories(TimeExample)

export default meta

export const Relative = story({
	title: 'Time',
	description:
		'How long ago, or how far off. The first one counts seconds: "Grab again" sets it to now. Hover one for the date and time. With scripts off each reads as its date and time.',
})

export const Absolute = story({
	title: 'Absolute',
	description: 'The date and time in the reader’s own time zone and the page’s language.',
	args: { format: 'absolute' },
})

export const Duration = story({
	title: 'Duration',
	description: 'The time that has passed since, like the run time of a download.',
	args: { format: 'duration' },
})
