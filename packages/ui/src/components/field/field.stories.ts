import { defineStories } from '../../stories/define-stories'
import FieldExample from './field.example.astro'

const { meta, story } = defineStories(FieldExample)

export default meta

export const Default = story({
	title: 'Field',
	description: 'A label, a control, a description and the errors of a submit attempt.',
})

export const ServerError = story({
	title: 'Server error',
	description: 'An error the server found shows from the first paint, before any script runs.',
	args: { serverError: 'Use lowercase letters only.' },
})

export const Disabled = story({
	title: 'Disabled',
	description: 'Disabled controls dim and leave the tab order.',
	args: { disabled: true },
})
