import { defineStories } from '../../stories/define-stories'
import PaginationExample from './pagination.example.astro'

const { meta, story } = defineStories(PaginationExample)

export default meta

export const Default = story({
	title: 'Pagination',
	description:
		'Links to every page. On the first page there is nothing before it to go to. The story site is static, so a link here changes the address and not the page shown: in the app the server renders the page the address names.',
})

export const Gaps = story({
	title: 'Gaps',
	description:
		'With many pages, the ends and the neighbors of the current page stay and the rest fold away. A phone keeps only the neighbors.',
	args: { page: 7, pageCount: 20 },
})

export const LastPage = story({
	title: 'Last page',
	description: 'On the last page there is nothing after it to go to.',
	args: { page: 20, pageCount: 20 },
})
