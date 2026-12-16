import { defineStories } from '../../stories/define-stories'
import ToastExample from './toast.example.astro'

const { meta, story } = defineStories(ToastExample)

export default meta

export const Default = story({
	title: 'Toast',
	description:
		'Each button calls `toast()` from a script of the page. Toasts stack, pause under the pointer and leave on their own.',
})

export const FromServer = story({
	title: 'From the server',
	description:
		'A toast the server rendered shows as the page loads, and the page needs no script for it.',
	args: { fromServer: true },
})
