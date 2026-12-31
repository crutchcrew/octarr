import { defineStories } from '../../stories/define-stories'
import DisclosureExample from './disclosure.example.astro'

const { meta, story } = defineStories(DisclosureExample)

export default meta

export const Default = story({
	title: 'Disclosure',
	description: 'A line that opens to show what is under it.',
})
