import { defineStories } from '../../stories/define-stories'
import ShelfExample from './shelf.example.astro'

const { meta, story } = defineStories(ShelfExample)

export default meta

export const Default = story({
	title: 'Shelf',
	description: 'A grid whose items lift under the pointer, or at a tap, and unfold to say more.',
})
