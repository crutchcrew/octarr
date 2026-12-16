# Agent guidance

Rules for coding agents working in this repository.

## Layout

A Bun workspace with one lockfile at the root. `apps/host` (`@octarr/host`) is the server-rendered
Astro host app, run with Bun, which composes bounded feature apps (`apps/downloads`, `apps/healer`)
through Astro integrations. `packages/core` (`@octarr/core`) holds the shared shell layouts, engine
transport, core API client, and generated API types. `packages/ui` (`@octarr/ui`) is the component
library and the theme; `bun run stories` serves its story site on port 6006. A feature app depends
on `@octarr/core` and `@octarr/ui`, never on another feature app or `@octarr/host`.

`engine/` is a Cargo workspace, the Rust side of octarr. `octarr-core` is the head (configuration,
the front door, sign-in, the database, jobs, the service registry), `octarr-tentacles` holds the clients for
the apps octarr reaches into, `octarr-healer` and `octarr-downloads` are services, and
`octarr-engine` builds the `octarr` binary that wires them together. A service crate depends on
`octarr-core` and `octarr-tentacles`, never on another service.

## Checks

Vite+ (`vp`) formats (oxfmt), lints (oxlint, type-aware) and runs cached tasks. Run these from the
root before you call a change done:

```sh
bun run check   # type checks, then format and lint
bun run test    # every package's unit tests
bun run build   # the app build
bun run fix     # formats and applies safe lint fixes; review the diff
```

`bun run e2e` in `apps/host` builds the app and the engine and runs the Playwright suite through
the engine on an empty database. Run it after a change to pages, the middleware or anything under
`engine/crates/octarr-core/src/auth`.

After a change under `engine/`, run these there:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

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
- Rust follows the lint table in `engine/Cargo.toml`: no `unsafe`, no `unwrap` or `expect`, no bare
  `#[allow]`. Where a lint is wrong for an item, scope `#[expect(<lint>, reason = "<why>")]` to
  that item. Third-party crates are declared once in `[workspace.dependencies]`, in alphabetical
  order, and a crate takes them with `<name>.workspace = true`.
- Rust tests sit in a `tests` module next to the code, or in `tests.rs` beside it when they grow
  long. A test that needs a clock uses tokio's paused time, never a real sleep.
