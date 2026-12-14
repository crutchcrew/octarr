/** The dimmed page behind a dialog. */
export const backdropClasses =
	'fixed inset-0 bg-overlay transition-opacity duration-200 data-ending-style:opacity-0 data-starting-style:opacity-0 motion-reduce:transition-none'

/** The panel of a dialog, centered in the viewport. */
export const contentClasses =
	'fixed inset-0 m-auto flex h-fit max-h-[calc(100dvh-2rem)] w-[min(30rem,calc(100vw-2rem))] flex-col gap-4 overflow-y-auto rounded-2xl border border-border bg-surface-raised p-6 text-foreground shadow-xl transition-[opacity,scale] duration-200 data-ending-style:scale-96 data-ending-style:opacity-0 data-starting-style:scale-96 data-starting-style:opacity-0 motion-reduce:transition-none'

export const titleClasses = 'text-lg font-semibold text-foreground'

export const descriptionClasses = 'text-sm text-muted-foreground'
