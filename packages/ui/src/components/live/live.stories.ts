import { defineStories } from '../../stories/define-stories'
import LiveExample from './live.example.astro'

const { meta, story } = defineStories(LiveExample)

export default meta

export const Default = story({
	title: 'Live',
	description:
		'A region that fetches itself again when the server says its topic changed. Open a row’s details or type a note, then report a change: both stay. Removing a download fetches the region at once. Dropping the stream shows it offline until it is back, and an ended session leaves the content stale. The stream and the server are simulated here.',
})
