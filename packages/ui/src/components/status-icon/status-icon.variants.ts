import { createVariants } from '../../lib/class-names'

export type StatusTone = 'neutral' | 'accent' | 'success' | 'warning' | 'destructive' | 'info'

/** What a status is drawn as. Each has a shape of its own, so none is told by its color alone. */
export type StatusGlyph =
	| 'alert'
	| 'arrow'
	| 'blocked'
	| 'calendar'
	| 'check'
	| 'clock'
	| 'cross'
	| 'folder'
	| 'gap'
	| 'half'
	| 'hidden'
	| 'pause'

export const statusIconVariants = createVariants(
	'relative inline-grid size-6 shrink-0 place-items-center rounded-full [&>svg]:size-3.5',
	{
		variants: {
			tone: {
				neutral: 'text-muted-foreground',
				accent: 'text-accent',
				success: 'text-success',
				warning: 'text-warning',
				destructive: 'text-destructive',
				info: 'text-info',
			},
		},
		defaultVariants: { tone: 'neutral' },
	},
)
