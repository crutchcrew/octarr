# octarr — Testing guidelines

Rules for writing tests in this repo. These are directives, not suggestions — follow them exactly, including in generated code.

## Frontend unit tests

1. **No hoisted test utilities.** Don't wrap test actions (`render`, `expect`, `userEvent`, etc.) in a shared helper function declared outside the `it`/`test` body — e.g. a module-level `async function expectSomeError(...)` called from several tests. Write the render/act/assert sequence directly inside each test case.
   - A helper hides what a test actually checks from anyone skimming the file, and from tooling: assertion-coverage lint rules (`vitest/expect-expect`) can only see `expect()` calls made directly inside the test body, not ones buried in a function the test happens to call — a test can pass lint while asserting nothing.
   - Plain data/fixture builders (e.g. a function that returns props) are fine — the rule is about hiding test _actions_, not about zero abstraction.

2. **Mocks are scoped to the test that uses them.** Don't declare a shared `vi.fn()`/mock at module or `describe` scope and reuse it across multiple `it`/`test` blocks. Create and configure mocks inside the test case that needs them.
   - Shared mocks carry state between tests (call counts, return values) unless every test remembers to reset them — scoping the mock per-test makes that class of bug impossible instead of relying on discipline.

3. **Prefer `vi.spyOn` for spying/mocking.** When a test needs to observe or override a function, use `vi.spyOn(object, 'method')` rather than `vi.fn()` standalone or manual reassignment. Restore it (or use `vi.restoreAllMocks()` in an `afterEach`) so the spy doesn't leak into other tests.

Lint (`@octarr/config/oxlint`'s `client` preset) enforces what it can — `vitest/expect-expect`, the `testing-library/*` rules — but it can't verify these guidelines fully (e.g. `vitest/no-standalone-expect` only catches an `expect()` at true module top-level, not one inside a helper function). Passing lint is not the same as following this document.
