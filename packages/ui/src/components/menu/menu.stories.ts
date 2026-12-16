import { defineStories } from '../../stories/define-stories'
import MenuExample from './menu.example.astro'

const { meta, story } = defineStories(MenuExample)

export default meta

export const Default = story({
	title: 'Menu',
	description: 'Actions and links behind a button, with arrow-key navigation and typeahead.',
})
