import { defineStories } from '../../stories/define-stories'
import CardExample from './card.example.astro'

const { meta, story } = defineStories(CardExample)

export default meta

export const Default = story({
	title: 'Card',
	description: 'A surface that groups related content.',
})
