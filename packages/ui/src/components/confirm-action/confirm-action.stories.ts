import { defineStories } from '../../stories/define-stories'
import ConfirmActionExample from './confirm-action.example.astro'

const { meta, story } = defineStories(ConfirmActionExample)

export default meta

export const Default = story({
	title: 'Confirm action',
	description:
		'A form that asks before it posts. The button opens an alert dialog. Confirming sends the form once, shows progress on the button and ends in a toast. With scripts off it is a plain form, and the server asks. The server is simulated here.',
})

export const Refused = story({
	title: 'Refused',
	description: 'The server refuses: its message shows in a toast and everything stays as it was.',
	args: { refused: true },
})

export const Plain = story({
	title: 'Plain',
	description: 'An action that can be repeated asks the same way, without the look of danger.',
	args: { variant: 'default' },
})
