import { defineStories } from '../../stories/define-stories'
import TableExample from './table.example.astro'

const { meta, story } = defineStories(TableExample)

export default meta

export const Default = story({
	title: 'Table',
	description: 'Rows of the same kind of thing, with a header, a row header and a caption.',
})

export const Narrow = story({
	title: 'Narrow',
	description: 'On a narrow screen the table keeps its columns and scrolls sideways.',
	args: { narrow: true },
})
