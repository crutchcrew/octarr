import { createVariants } from '../../lib/class-names'

export type ButtonVariant = 'primary' | 'secondary' | 'outline' | 'ghost' | 'destructive'

export type ButtonSize = 'sm' | 'md' | 'lg' | 'icon'

export interface ButtonOwnProps {
	variant?: ButtonVariant
	size?: ButtonSize
}

/** The classes of a button, shared by the native button and the link that looks like one. */
export const buttonVariants = createVariants(
	'inline-flex shrink-0 cursor-default items-center justify-center gap-2 rounded-lg text-sm font-medium whitespace-nowrap transition-colors select-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-50 aria-disabled:pointer-events-none aria-disabled:opacity-50 [&_svg]:size-4 [&_svg]:shrink-0',
	{
		variants: {
			variant: {
				primary: 'bg-accent text-accent-foreground hover:bg-accent-hover',
				secondary: 'bg-muted text-foreground hover:bg-hover active:bg-pressed',
				outline: 'border border-input text-foreground hover:bg-hover active:bg-pressed',
				ghost: 'text-foreground hover:bg-hover active:bg-pressed',
				destructive: 'bg-destructive text-destructive-foreground hover:opacity-90',
			},
			size: {
				sm: 'h-8 px-3',
				md: 'h-10 px-4',
				lg: 'h-11 px-5 text-base',
				icon: 'size-10',
			},
		},
		defaultVariants: { variant: 'primary', size: 'md' },
	},
)
