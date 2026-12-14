import { defineStories } from '../../stories/define-stories'
import DialogExample from './dialog.example.astro'

const { meta, story } = defineStories(DialogExample)

export default meta

export const Default = story({
	title: 'Dialog',
	description: 'A modal panel over a dimmed page. Escape and the backdrop close it.',
})
