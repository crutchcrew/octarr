import { defineStories } from '../../stories/define-stories'
import AvatarExample from './avatar.example.astro'

const { meta, story } = defineStories(AvatarExample)

export default meta

export const Default = story({
	title: 'Avatar',
	description: 'Initials until the picture loads, and when it fails to.',
})
