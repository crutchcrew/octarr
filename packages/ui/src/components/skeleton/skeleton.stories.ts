import { defineStories } from '../../stories/define-stories'
import SkeletonExample from './skeleton.example.astro'

const { meta, story } = defineStories(SkeletonExample)

export default meta

export const Default = story({
	title: 'Skeleton',
	description: 'The shape of content that is still loading.',
})
