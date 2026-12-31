import { defineStories } from '../../stories/define-stories'
import StatusIconExample from './status-icon.example.astro'

const { meta, story } = defineStories(StatusIconExample)

export default meta

export const Default = story({
	title: 'Status icon',
	description: 'A status as one small sign, with a ring around it for how far along it is.',
})
