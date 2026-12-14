import { defineStories } from '../../stories/define-stories'
import PasswordInputExample from './password-input.example.astro'

const { meta, story } = defineStories(PasswordInputExample)

export default meta

export const Default = story({
	title: 'Password input',
	description: 'The button shows and hides what was typed.',
})
