import { Button as BaseButton, type ButtonProps as BaseButtonProps } from "@base-ui/react/button"

export interface ButtonProps extends Omit<BaseButtonProps, "className"> {
	children: React.ReactNode
}

export function Button(props: ButtonProps) {
	return <BaseButton {...props} />
}
