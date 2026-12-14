import { defineStories } from '../../stories/define-stories'
import BadgeExample from './badge.example.astro'

const { meta, story } = defineStories(BadgeExample)

export default meta

export const Default = story({
	title: 'Badge',
	description: 'A status word in each intent.',
})
