import { defineStories } from '../../stories/define-stories'
import TabsExample from './tabs.example.astro'

const { meta, story } = defineStories(TabsExample)

export default meta

export const Default = story({
	title: 'Tabs',
	description: 'Arrow keys move between tabs; a disabled tab is skipped.',
})
