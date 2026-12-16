import { buttonVariants } from '../button'

/**
 * The corner of the viewport the toasts stack in. It is as tall as the stack, so with no toast it
 * covers nothing, and it stays out of the page until its element is defined.
 */
export const regionClasses =
	'm-4 h-(--toast-front-height) w-[min(22.5rem,calc(100vw-2rem))] data-expanded:h-[calc(var(--toast-stack-height)+(var(--toast-count)-1)*0.75rem)] [&:not(:defined)]:hidden'

/**
 * One toast. The region gives each its place in the stack: collapsed, the older ones peek out
 * behind the newest at its height; expanded, each moves up by the heights in front of it. A swipe
 * drags the toast, and a toast swiped away leaves the way it was pushed.
 */
export const toastClasses = [
	'absolute inset-x-0 bottom-0 flex items-start gap-3 overflow-hidden rounded-xl border border-border bg-surface-raised p-3.5 text-sm text-foreground shadow-lg select-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring',
	'z-[calc(100-var(--toast-index))] h-(--toast-height) translate-x-[var(--toast-swipe-x,0px)] translate-y-[calc(var(--y)+var(--toast-swipe-y,0px))] scale-[calc(1-var(--toast-index)*0.05)] transition-[translate,scale,opacity,height] duration-300 [--y:calc(var(--toast-index)*-0.75rem)] motion-reduce:transition-opacity',
	'not-data-front:not-data-expanded:h-(--toast-front-height)',
	'data-expanded:scale-100 data-expanded:[--y:calc(-1*(var(--toast-offset)+var(--toast-index)*0.75rem))]',
	'data-starting-style:transition-none data-starting-style:not-data-front:opacity-0 data-starting-style:data-front:[--y:100%]',
	'data-ending-style:opacity-0 data-ending-style:data-[swipe-direction=down]:[--y:100%] data-ending-style:data-[swipe-direction=left]:-translate-x-full data-ending-style:data-[swipe-direction=right]:translate-x-full',
	'data-swiping:transition-none',
].join(' ')

/** The icon of a toast's type. */
export const iconClasses = 'mt-0.5 size-4 shrink-0'

/** The button of a toast's action, like Undo. */
export const actionClasses = buttonVariants({
	variant: 'outline',
	size: 'sm',
	class: '-my-1 h-7 px-2.5 text-xs',
})

/** The button that dismisses a toast. */
export const closeClasses =
	'-my-1 -me-1 grid size-7 shrink-0 cursor-default place-items-center rounded-md text-muted-foreground hover:bg-hover hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring [&_svg]:size-4'
