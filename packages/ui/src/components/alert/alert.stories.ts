import { defineStories } from '../../stories/define-stories'
import AlertExample from './alert.example.astro'

const { meta, story } = defineStories(AlertExample)

export default meta

export const Default = story({
	title: 'Alert',
	description: 'A message in the flow of the page, with and without a title, in each intent.',
})
