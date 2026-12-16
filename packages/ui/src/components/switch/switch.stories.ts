import { defineStories } from '../../stories/define-stories'
import SwitchExample from './switch.example.astro'

const { meta, story } = defineStories(SwitchExample)

export default meta

export const Default = story({
	title: 'Switch',
	description: 'A setting that applies at once, on and off.',
})

export const Disabled = story({
	title: 'Disabled',
	description: 'Disabled switches dim and ignore the press.',
	args: { disabled: true },
})
