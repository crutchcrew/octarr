import { defineStories } from '../../stories/define-stories'
import MappingTableExample from './mapping-table.example.astro'

const { meta, story } = defineStories(MappingTableExample)

export default meta

export const Default = story({
	title: 'Mapping table',
	description:
		'The files of a download and the episodes the mapper proposed. Pick another episode, or "Do not import", for any file. Two files on one episode are marked, the summary says so, and Approve waits until they are apart. Reset goes back to the proposal. With scripts off the table reads and submits as it is.',
})

export const Conflict = story({
	title: 'Conflict',
	description:
		'The proposal itself maps two files to one episode: one through a multi-episode file. The server marks them before any script runs.',
	args: { conflict: true },
})

export const Narrow = story({
	title: 'Narrow',
	description: 'On a phone the table scrolls sideways, and the summary and buttons wrap.',
	args: { narrow: true },
})
