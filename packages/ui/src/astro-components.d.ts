/*
 * The root type check can't read `.astro` files, so it sees component imports through this stand-in.
 * Like Astro's own typing, a component is a function of its props; `astro check` checks the real props.
 */
declare module '*.astro' {
	import type { AstroComponentFactory } from 'astro/runtime/server/index.js'

	// oxlint-disable-next-line typescript/no-unnecessary-type-parameters -- The stand-in takes whatever props a story passes
	const Component: <Props>(props: Props) => ReturnType<AstroComponentFactory>

	export default Component
}
