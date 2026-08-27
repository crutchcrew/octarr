import { render, screen } from "@testing-library/react"
import { describe, expect, it } from "vitest"

import { Button } from "./button"

describe(Button, () => {
	it("renders", () => {
		render(<Button>Button</Button>)
		expect(screen.getByRole("button")).toHaveTextContent("Button")
	})
})
