import { defineStories } from '../../stories/define-stories'
import ButtonExample from './button.example.astro'
import type { ButtonVariant } from './button.variants'

const { meta, story } = defineStories(ButtonExample)

const all: ButtonVariant[] = ['primary', 'secondary', 'outline', 'ghost', 'destructive']

export default meta

export const Variants = story({
	title: 'Button',
	description: 'Every variant in every size.',
	args: { variants: all },
})

export const Disabled = story({
	title: 'Disabled',
	description: 'Disabled buttons dim and ignore the press.',
	args: { variants: all, disabled: true },
})

export const IconOnly = story({
	title: 'Icon only',
	description: 'A square button named by its `aria-label`.',
	args: { variants: all, icon: true },
})

export const Link = story({
	title: 'Link',
	description: 'A link that looks like a button.',
	args: { variants: ['primary', 'outline'], link: true },
})
