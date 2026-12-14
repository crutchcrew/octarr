import { defineStories } from '../../stories/define-stories'
import CheckboxExample from './checkbox.example.astro'

const { meta, story } = defineStories(CheckboxExample)

export default meta

export const Default = story({
	title: 'Checkbox',
	description: 'Unchecked and checked boxes inside a native label, which takes the press.',
})

export const Disabled = story({
	title: 'Disabled',
	description: 'Disabled boxes dim and ignore the press.',
	args: { disabled: true },
})
