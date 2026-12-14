import { env } from 'bun'

// Process entry (`bun src/start.ts`): the Node adapter's standalone server, which reads HOST and PORT when it loads
env.HOST = env.OCTARR_HOST ?? env.HOST ?? '127.0.0.1'

env.PORT = env.OCTARR_PORT ?? env.PORT ?? '7575'

// A URL keeps the type checker away from a file that only exists after a build
await import(new URL('../dist/server/entry.mjs', import.meta.url).href)
