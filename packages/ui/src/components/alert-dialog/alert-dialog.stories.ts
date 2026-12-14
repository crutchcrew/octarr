import { defineStories } from '../../stories/define-stories'
import AlertDialogExample from './alert-dialog.example.astro'

const { meta, story } = defineStories(AlertDialogExample)

export default meta

export const Default = story({
	title: 'Alert dialog',
	description: 'A question that needs an answer: the backdrop does not close it.',
})
