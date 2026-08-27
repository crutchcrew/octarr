# @octarr/config

Combination of code infrastructure tooling with configuration presets.

> **Status:** this phase ships **client-only** presets — `oxfmt` (`client` + `scripts`), `oxlint` (`client` + `scripts`), `tsconfig` (`vite`, `client`, `bun`), and `lint-staged`. There's no `vitest` preset: each package writes its own `vitest.config.ts` directly (see `packages/ui/.config/vitest.config.ts` for an example). Server presets are deliberately **not yet built** (no empty stubs shipped for them) — they're reserved for a future pass.

- `@octarr/config/oxfmt` – exports `configs`, a `Record<string, OxfmtConfig>` of plain config objects. Pass one straight into oxfmt's own `defineConfig()`.
  - `configs.client` – client-specific rules on top of the shared base (Tailwind class sorting via `sortTailwindcss`, and import grouping for `react`/external/`components`/`utils`/relative imports).
  - `configs.scripts` – the shared base only, for tooling/config scripts (`.config/*.config.ts`, etc.) that don't need client-specific formatting.
  - _(future)_ `configs.server` – server-specific preset, once built.
- `@octarr/config/oxlint` – exports `configs`, a `Record<string, OxlintConfig>` of plain config objects. Pass one straight into oxlint's own `defineConfig()`. Each preset already carries its own `overrides` (e.g. `configs.client` relaxes rules and enables the `vitest` env for `**/*.spec.{ts,tsx}` files), so there's no separate test-file preset to compose in.
  - `configs.client` – browser env, with relaxed rules like `typescript/prefer-readonly-parameter-types` for component/block code.
  - `configs.scripts` – Node env, for tooling/config scripts.
  - _(future)_ `configs.server` – server-specific preset, once built.
- `@octarr/config/tsconfig/vite` – `@tsconfig/bases/strictest` + `@tsconfig/bases/vite-react`, for Vite-built client code.
- `@octarr/config/tsconfig/client` – extends `tsconfig/vite`, clearing ambient `types` so a package only picks up the `@types/*` it explicitly needs.
- `@octarr/config/tsconfig/bun` – `@tsconfig/bases/strictest` + `@tsconfig/bases/bun`, for Bun-run server/tooling code.
- `@octarr/config/lint-staged` – a ready-to-use `lint-staged` config object (`oxlint --fix` + `oxfmt` on staged JS/TS, `oxfmt` on staged JSON/MD). Re-export it directly — see Usage below.

## Usage

```ts
// oxfmt.config.ts
import { defineConfig } from "oxfmt"
import { configs } from "@octarr/config/oxfmt"
export default defineConfig(configs.client)
```

```ts
// oxlint.config.ts
import { defineConfig } from "oxlint"
import { configs } from "@octarr/config/oxlint"
export default defineConfig(configs.client)
```

```jsonc
// tsconfig.json
{ "extends": "@octarr/config/tsconfig/client" }
```

```js
// lint-staged.config.js
export { default } from "@octarr/config/lint-staged"
```

## Dependencies

Every tool this package configures — `oxfmt`, `oxlint`, `oxlint-tsgolint`, `lint-staged`, `vitest`, `typescript`, `happy-dom` — is a `peerDependency`, not a bundled `dependency`: each consuming package installs the actual tool itself (and can pin its own version there), while `@octarr/config` only supplies the preset that configures it. `@tsconfig/bases` is the one real `dependency`, since `tsconfig.json`'s `extends` resolves through Node module resolution rather than an import statement.

## Extending & extracting this package

`package.json` sets `"private": true` today simply because nothing needs to publish this package yet — not because it's structurally tied to this monorepo. It's already built so that flipping that flag later should be close to a no-op:

- A real `exports` map is the only public surface — every subpath above is explicit; there's no reaching into internal files (no deep imports like `@octarr/config/oxlint.ts`).
- Tool dependencies are already `peerDependencies`, so extraction doesn't require re-deciding how they're declared — each consumer already controls its own installed version.
- No relative imports reach outside the package directory (e.g. no `../../other-package`).

Going from monorepo-internal to a standalone publishable package would additionally require:

- Dropping `"private": true`.
- Adding `publishConfig`, `repository`, `license`, and `author` fields.
- Possibly a build step (compiling the `.ts` config files to `dist/` output) if targeting consumers on Node versions/tooling that can't load `.ts` config files directly — today's exports resolve straight to source.
