import type { AstroComponentFactory } from 'astro/runtime/server/index.js'

import StoryFrame from './story-frame.astro'

type AstroComponent<Props> = (props: Props) => ReturnType<AstroComponentFactory>

interface StoryOptions<Props> {
	title: string
	description: string
	args?: Props
}

interface Story<Props> {
	args: Props | undefined
	decorators: { component: typeof StoryFrame; props: { title: string; description: string } }[]
}

interface Stories<Props> {
	meta: { component: AstroComponent<Props> }
	story: (options: StoryOptions<Props>) => Story<Props>
}

/**
 * Astrobook reads only `args` and `decorators` from a story and has no global decorators, so every
 * story goes through `story()`, which wraps it in the frame with its title and description.
 */
export function defineStories<Props>(component: AstroComponent<Props>): Stories<Props> {
	return {
		meta: { component },
		story: ({ title, description, args }) => ({
			args,
			decorators: [{ component: StoryFrame, props: { title, description } }],
		}),
	}
}
