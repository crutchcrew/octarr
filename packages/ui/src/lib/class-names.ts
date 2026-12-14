import { cx as clsx, cva } from 'class-variance-authority'
import { twMerge } from 'tailwind-merge'

/** Joins class names, and lets a later Tailwind class override an earlier one that sets the same property. */
export function cx(...args: Parameters<typeof clsx>): string {
	return twMerge(clsx(...args))
}

/** Defines a component's class-name variants, merged the way {@link cx} merges. */
export function createVariants<TParams>(
	...args: Parameters<typeof cva<TParams>>
): (params?: Parameters<ReturnType<typeof cva<TParams>>>[0]) => string {
	const variants = cva<TParams>(...args)

	return (params) => twMerge(variants(params))
}
