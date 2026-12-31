import { defineStories } from '../../stories/define-stories'
import PosterExample from './poster.example.astro'

const { meta, story } = defineStories(PosterExample)

export default meta

export const Default = story({
	title: 'Poster',
	description: 'A title’s poster, and the title itself until it loads or when there is none.',
})
