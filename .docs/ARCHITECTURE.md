# octarr

The project goal is to provide a consistent UI/UX for *arr stack applications in one place.

## Prerequisites

The *arr stack typically runs on homelab hardware — anything from a full server to a Raspberry Pi, with the latter being the more likely target. That makes performance a first-class goal, to be reached using TypeScript as the main (and probably only) language for both client and server.

## Roadmap

1. **Stage 1 — View-only parity.** Implement UI with functional parity for all services in view-only mode: a set of dashboards that let you look through the full *arr stack.
2. **Stage 2 — Full management.** Add the ability to create, edit, and delete any data the underlying services support managing.

## Principles

1. The application must be as performant as possible within whatever technical stack is used.
2. Performance must not come at the cost of approachability: the stack and implementation have to stay easy to understand, easy to maintain, and common enough that potential contributors aren't scared away.
3. Avoid overhead wherever possible.
4. New technology that improves performance without requiring radical changes should be tested, benchmarked, and considered for adoption — e.g. Bun is used as the fastest available JS runtime; WebAssembly or `vercel/scriptc` can be used to offload work to a more performant environment.
5. All of the above applies equally to client and server code.

## Projected tech stack

| Category                | Choice                                                                                                                                                                                                                                                      |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Monorepo                | Turbo                                                                                                                                                                                                                                                       |
| Language                | TypeScript (primary); Go or TypeScript for WebAssembly modules; `vercel/scriptc` considered if applicable                                                                                                                                                   |
| Environment             | Bun — single process, single container                                                                                                                                                                                                                      |
| Host routing            | Plain Vite SPA; a single [TanStack Router](https://tanstack.com/router) instance, created by the host, that remotes register their own routes into                                                                                                          |
| Client composition      | Module Federation (`@module-federation/vite`) — dynamically loads each configured service's remote into the host's persistent shell; React and TanStack Router are shared singletons, so remotes use the host's live router and context instead of a bridge |
| API layer               | Raw `Bun.serve` catch-all dispatches to a runtime-populated registry; each service's own routes are an [Elysia](https://elysiajs.com) app for schema validation and end-to-end typed clients via Eden Treaty                                                |
| UI rendering            | React (Preact may be considered as a lighter-weight swap)                                                                                                                                                                                                   |
| Bundler                 | Vite                                                                                                                                                                                                                                                        |
| Tests                   | Vitest                                                                                                                                                                                                                                                      |
| Lint / format           | oxc                                                                                                                                                                                                                                                         |
| Dependency version sync | [syncpack](https://syncpack.dev) — pins React and TanStack Router to one exact version across every workspace package (`.config/syncpack.config.ts`, `bun run syncpack:lint` / `syncpack:format` / `syncpack:fix`)                                          |
| Git hooks               | [lefthook](https://lefthook.dev) — pre-commit runs `lint-staged` (fmt/lint on staged files), pre-push checks the lockfile isn't drifted, post-checkout syncs dependencies                                                                                   |

## Project structure

```
apps/
  host/                # entrypoint application
  jellyfin/
  seerr/
  radarr/
  sonarr/
  prowlarr/
  indexarr/
  downloads/            # all download clients in one place
  (more)/               # music, books, audiobooks, images, etc. once core services are done

packages/                # shared across all octarr applications
  config/                # shared config for tooling (oxfmt/oxlint/tsconfig/lint-staged presets)
                          # see packages/config/README.md for the public exports map — the
                          # source of truth for its API, not this tree
  lib/
    client/               # client-only utilities
    server/               # server-only utilities
    isomorphic/           # utilities usable on both client and server
  ui/
    src/
      components/         # shared UI component library
      blocks/             # layouts, generic reusable parts of UI
      utils/              # utilities
```

## apps/host

The host application is the entrypoint of the project.

### Persistent shell

The host renders a single, top-level layout that never tears down while navigating between services.

The host is a single Vite-built SPA (no per-service processes, no SSR) sharing one document and JS runtime with every service, which is mounted into it at runtime via Module Federation.

### Initial load and skeletons

Bun serves the SPA's `index.html` for every non-API route. Before responding, it inspects the path prefix, looks up the matching service in the registry, and inlines that service's static skeleton markup into the shell. Each service package exports its skeleton as a plain HTML string — no server-side React, no SSR pipeline, just string templating over a prebuilt shell. React then mounts over it once the host and remote scripts arrive.

Skeleton granularity is per-service, not per sub-route: the host deliberately knows nothing about a remote's internal routing, so `/jellyfin/movies` and `/jellyfin/settings` get the same Jellyfin-shaped skeleton. The host chrome (sidebar, footer) is part of the static shell and paints on every route regardless. A skeleton only exists in the registry if its service is configured.

### Dynamic application registration

The host mounts applications dynamically, based on which services are configured: routes and nav menus for a service register only once it's configured, and nothing is bundled into the host for a service that isn't.

**Client**
The host creates a single [TanStack Router](https://tanstack.com/router) instance. For each configured service, it fetches the remote over Module Federation and has the remote register its own routes and nav menu directly into that instance:

```tsx
registerRemotes(configuredServices.map(({ id, remoteEntry }) => ({ name: id, entry: remoteEntry })))

for (const { id, basepath } of configuredServices) {
	const remote = await loadRemote<ServiceModule>(`${id}/app`)
	remote.registerRoutes(router, basepath) // remote adds its routeTree under basepath
	shell.registerNavMenu(id, remote.NavMenu)
}
```

Remotes are loaded manually like this, rather than via MF's build-time `import` syntax, so that one unreachable or broken remote degrades to a single failed service instead of a blank dashboard. React and `@tanstack/react-router` are declared as Module Federation shared singletons, so every mounted remote runs against the same router instance the host created — a remote's `useRouter()`/`useNavigate()` sees the same matches and context the host does.

**Server**
A single Bun process handles all API traffic. A catch-all `Bun.serve` handler dispatches requests through an in-memory `Map<serviceId, handler>` registry, populated by dynamically `import()`-ing a service's backend module and calling its `register(config)` export — once at boot for already-configured services, and again whenever a service is added, updated, or removed from settings. Each service's `register(config)` builds and returns its own [Elysia](https://elysiajs.com) app; the registry stores it and dispatches with its `.fetch(request)` method, a plain, standard-`Request`-in/`Response`-out function — Elysia never calls `.listen()` or binds its own port, so the single-process model is unaffected.

**Idle cost of unconfigured/unused services**
An unconfigured service costs nothing because its module is never imported. For a configured-but-unused service: handlers are stateless per-request, and anything long-lived (upstream HTTP clients, pollers, SSE/WebSocket connections to the underlying service) is opened lazily on first subscriber and reference-counted, so it closes again when the last subscriber disconnects.

**End-to-end typesafety**
Each service package owns both its frontend and backend, so its Elysia app's type is exported and consumed directly by its own frontend via [Eden Treaty](https://elysiajs.com/eden/overview) (`typeof app` → a fully-typed client, no code generation, no schema-sharing protocol). This is scoped per service rather than to one whole-app type.

**Unconfigured applications**
Requests to a route for an application that hasn't been configured yet redirect to that application's setup page — e.g. `GET /jellyfin/api/movies` → `307 Redirect` → `/settings/apps/new?app=jellyfin`. Users without sufficient permissions to configure applications instead see a "not configured — ask your administrator" message.

### Responsibilities

1. **Onboarding**
   Presented on first run. Walks the user through:
   - Account creation
   - Application configuration
   - A prompt into the dashboard with all configured services

2. **Authentication**
   - Global authn check, run in the `Bun.serve` catch-all before either HTML or an API response is resolved, that passes the request through or redirects to the login page
   - Login page with a login form
   - JWT-based authentication
   - Because everything is one process on one origin, the token travels as a normal same-origin cookie and there is no cross-service propagation problem to solve. Services never receive browser traffic directly, so this check is the single chokepoint — a service's handlers cannot be reached without passing it.

3. **Authorization**
   - Global authz check, run after the authn check, allows access or returns a 403 Forbidden page when the user lacks permission for the route

4. **Settings**
   - **System** — general system settings
   - **Applications** — same UI/UX as application configuration during onboarding; add, edit, or remove services
   - **Users** — manage users and edit user permissions
   - Any other settings needed at the global level

### Applications

Each application in the stack implements the full feature set of the original UI of the service it connects to, plus additional informational/useful interfaces that help maintain or use the *arr stack more efficiently (e.g. additional dashboards, insights, etc.).

## packages

### config

Centralizes shared tooling config for the monorepo: `oxfmt`, `oxlint`, `tsconfig`, and `lint-staged` presets, each exposed as an explicit subpath export. There's no `vitest` preset — each package writes its own `vitest.config.ts` directly. Today it only ships client-focused presets (plus a `scripts` preset for tooling/config code); server presets are reserved for a future pass. It's built to be extractable from this monorepo later — a real `exports` map as its only public surface, peer (not bundled) dependencies on every tool it configures, and no relative imports reaching outside the package — see its own README's "Extending & extracting" section for details.

### ui

UI code shared throughout all applications.

**Stack**

- Base UI — headless component library
- TailwindCSS — simple and lightweight styling

**Contents**

- `ui/src/components` — a simple, lightweight UI library that powers all applications' UI
- `ui/src/blocks` — shared layouts and reusable, composable components that render larger portions of UI (see [shadcn/blocks](https://ui.shadcn.com/blocks) for a library serving the same purpose)
- `ui/src/utils` — UI-only helpers, e.g. class name composition (`cx`) and variant styling (`createVariants`) on top of `class-variance-authority`/`tailwind-merge`

### lib

Project-related utilities.

**Contents**

- `lib/client` — client-only utilities
- `lib/server` — server-only utilities
- `lib/isomorphic` — utilities usable on both client and server
