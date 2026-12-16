import { buttonVariants } from '../button'

/** A page number: a quiet square that fills with the accent on the current page. */
export const pageClasses = buttonVariants({
	variant: 'ghost',
	size: 'icon',
	class:
		'size-9 tabular-nums aria-[current=page]:bg-accent aria-[current=page]:text-accent-foreground',
})

/** Previous and next: an arrow, and a word once there is room for it. */
export const stepClasses = buttonVariants({
	variant: 'ghost',
	size: 'sm',
	class: 'h-9 gap-1 px-2.5 [&_svg]:rtl:rotate-180',
})
