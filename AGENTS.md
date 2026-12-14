# Agent guidance

Rules for coding agents working in this repository.

## Layout

A Bun workspace with one lockfile at the root. `packages/app` is the server-rendered Astro app, run
with Bun. `packages/ui` is the component library and the theme; `bun run stories` serves its story
site on port 6006.

## Checks

Vite+ (`vp`) formats (oxfmt), lints (oxlint, type-aware) and runs cached tasks. Run these from the
root before you call a change done:

```sh
bun run check   # type checks, then format and lint
bun run test    # every package's unit tests
bun run build   # the app build
bun run fix     # formats and applies safe lint fixes; review the diff
```

`bun run e2e` in `packages/app` builds the app and runs the Playwright suite against it on an empty
database. Run it after a change to pages, the middleware or anything under `src/server/auth`.

## Rules

- Follow the oxlint rules. Fix the code rather than silencing a rule. Where an ignore is
  unavoidable, scope it to the line and leave a comment with it saying why:
  `// oxlint-disable-next-line <rule> -- <why>`.
- TypeScript on Bun. Import Bun's APIs from `'bun'` rather than the `Bun` global, and prefer them to
  Node's.
- Astro renders on the server. Interaction comes from custom elements, not from a UI framework.
- Style with the theme tokens in `packages/ui/src/theme.css`, never raw colors.
- A component lives in `packages/ui/src/components/<name>/` with an `index.ts` that only re-exports,
  one `<name>.example.astro` and one `<name>.stories.ts`. Behavior comes from `@ui-sdk/web` elements
  (`ui-*`), wrapped so pages never use them directly. On those elements pass a boolean as
  `value || undefined`: Astro writes `false` as the string `"false"`.
- Tests sit next to the code they test (`*.spec.ts`), on `bun:test`, with one top-level `describe`
  per file. Write the act and assert steps inside each test, and create mocks inside the test that
  uses them.
- Comments explain why, not what, and start with a capital letter.
- Keep documents about plans and design out of this repository.
