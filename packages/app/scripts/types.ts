/**
 * Writes the TypeScript types of the engine's API into `src/server/engine/api`, held to this
 * repository's lint and format rules. `bun run types` at the root runs it; CI runs it and fails
 * when the files differ from the ones checked in.
 */
import { $ } from 'bun'

const dir = 'src/server/engine/api'

/** One pass of the lint fixes over the generated files. What it leaves is reported later. */
async function fix(): Promise<void> {
	await $`vp lint --fix --fix-suggestions ${dir}`.nothrow().quiet()
}

// The export is a test of the engine's, behind the `ts` feature, so the release build has none of it
await $`cargo test --locked --manifest-path ../../engine/Cargo.toml -p octarr-engine --features ts --bin octarr types::`

// The generator writes `Array<T>` and `type T = {}`. Each pass of the fixes rewrites the
// outermost `Array<…>` it finds, so a nested one takes a pass per level.
await fix()

await fix()

await fix()

// Whatever the fixes could not settle fails here, with the rule that says why
await $`vp lint ${dir}`

await $`vp fmt ${dir}`
