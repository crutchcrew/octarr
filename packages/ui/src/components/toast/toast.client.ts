import {
	toast as show,
	type ToastContent,
	type ToastOptions as SdkToastOptions,
} from '@ui-sdk/web/toast'

type SdkOptions = SdkToastOptions<ToastContent>

/**
 * What a toast can carry. The toaster draws an action as a button and has its own dismiss button,
 * so the SDK's link action (`action.href`) and its `cancel` button are refused by the type: a page
 * that passed one would get a button that goes nowhere, or no button at all. `never`, not just
 * left out, so an options object built somewhere else is refused too.
 */
export type ToastOptions = Omit<SdkOptions, 'action' | 'cancel'> & {
	action?: Omit<NonNullable<SdkOptions['action']>, 'href'> & { href?: never }
	cancel?: never
}

type Message = ToastContent | ToastOptions

type Show = (message: Message, options?: ToastOptions) => string

type Settled<Value> = Message | ((value: Value) => Message)

interface Toaster extends Show {
	success: Show
	error: Show
	info: Show
	warning: Show
	loading: Show
	/* Shows `loading` until the promise settles, then what it settled as. */
	promise: <Value>(
		promise: Promise<Value> | (() => Promise<Value>),
		messages: { loading: Message; success?: Settled<Value>; error?: Settled<unknown> },
		options?: ToastOptions,
	) => string
	/* False when the toast is gone already. */
	update: (id: string, options: Message) => boolean
	/* Closes one toast, or every one without an id. */
	dismiss: (id?: string) => void
	/* The queue as it is now, and a way to hear when it changes. */
	toasts: (typeof show)['toasts']
	subscribe: (typeof show)['subscribe']
}

/**
 * Shows a toast from a page's own script: `toast('Saved')`, `toast.success(…)`, `toast.error(…)`,
 * `toast.promise(…)`. The layout's toaster draws it.
 */
export const toast: Toaster = show

export type { ToastType } from '@ui-sdk/web/toast'
