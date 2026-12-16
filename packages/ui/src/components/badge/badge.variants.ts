import { createVariants } from '../../lib/class-names'

export type BadgeVariant = 'neutral' | 'accent' | 'success' | 'warning' | 'destructive' | 'info'

/** A status word: the text carries the intent's color over a faint fill of it. */
export const badgeVariants = createVariants(
	'inline-flex h-6 items-center gap-1 rounded-full px-2.5 text-xs font-medium whitespace-nowrap [&_svg]:size-3',
	{
		variants: {
			variant: {
				neutral: 'bg-muted text-foreground',
				accent: 'bg-accent/12 text-accent',
				success: 'bg-success/12 text-success',
				warning: 'bg-warning/14 text-warning',
				destructive: 'bg-destructive/12 text-destructive',
				info: 'bg-info/12 text-info',
			},
		},
		defaultVariants: { variant: 'neutral' },
	},
)
