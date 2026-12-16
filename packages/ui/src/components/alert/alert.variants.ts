import { createVariants } from '../../lib/class-names'

export type AlertVariant = 'info' | 'success' | 'warning' | 'destructive'

/** A message in the page's flow: an edge and a faint fill in the intent's color. */
export const alertVariants = createVariants(
	'flex gap-3 rounded-xl border px-4 py-3 text-sm text-foreground [&_svg]:mt-0.5 [&_svg]:size-4 [&_svg]:shrink-0',
	{
		variants: {
			variant: {
				info: 'border-info/30 bg-info/8 [&_svg]:text-info',
				success: 'border-success/30 bg-success/8 [&_svg]:text-success',
				warning: 'border-warning/35 bg-warning/10 [&_svg]:text-warning',
				destructive: 'border-destructive/30 bg-destructive/8 [&_svg]:text-destructive',
			},
		},
		defaultVariants: { variant: 'info' },
	},
)
