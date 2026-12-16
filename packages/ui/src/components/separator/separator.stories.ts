import { defineStories } from '../../stories/define-stories'
import SeparatorExample from './separator.example.astro'

const { meta, story } = defineStories(SeparatorExample)

export default meta

export const Default = story({
	title: 'Separator',
	description: 'A line between groups, horizontal or vertical.',
})
