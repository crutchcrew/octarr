import { defineStories } from '../../stories/define-stories'
import InputExample from './input.example.astro'

const { meta, story } = defineStories(InputExample)

export default meta

export const Default = story({
	title: 'Input',
	description: 'Placeholder, filled, read-only and disabled.',
})
