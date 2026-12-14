import { defineStories } from '../../stories/define-stories'
import TooltipExample from './tooltip.example.astro'

const { meta, story } = defineStories(TooltipExample)

export default meta

export const Default = story({
	title: 'Tooltip',
	description: 'Names an icon button on hover and on keyboard focus.',
})
