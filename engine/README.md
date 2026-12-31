# octarr engine

The Rust side of octarr, and its front door. The `octarr` binary is the only network listener and
the only part that keeps state: it holds the database, signs people in and decides who may open
what. It runs the web process (the Astro host app in `apps/host`, on Bun) as a child on a loopback
port, restarts it when it dies or hangs, and proxies pages and assets to it. The app draws the
pages and decides nothing.

```
browser ──▶ octarr (OCTARR_PORT, 7575) ──▶ bun src/start.ts (127.0.0.1:OCTARR_WEB_PORT, 7576)
```

| Crate              | What it holds                                                                       |
| ------------------ | ----------------------------------------------------------------------------------- |
| `octarr-core`      | Configuration, logs, metrics, the proxy, the supervisor, routes, the database, jobs |
|                    | and sign-in (`auth`)                                                                |
| `octarr-engine`    | The `octarr` binary: the boot and shutdown sequences that wire the rest together    |
| `octarr-tentacles` | Clients for the apps octarr reaches into                                            |
| `octarr-healer`    | The healer service                                                                  |
| `octarr-downloads` | The downloads service                                                               |

## Run it in development

From the repository root, `bun run dev` starts the engine in front of `astro dev`, so pages reload
as you edit them and every request still passes the engine:

```sh
bun install
bun run dev                                    # http://localhost:7575
```

That is `OCTARR_WEB_COMMAND='bun --bun astro dev --ignore-lock' cargo run -p octarr-engine --
dev`, from the app package. `--ignore-lock` keeps the development server in the foreground, as the
engine's child, wherever it is started from. Development is the `dev` command and never a
setting: a setting could ride along into a release, and development loosens the gate and the page
policy. `OCTARR_WEB_DEV`, set to anything but `0` without `octarr dev`, is refused. The reload socket is the one thing that goes around the
engine: the browser opens it on the web process's own port. A change under `engine/` takes a
restart. Astro's development toolbar is off: see the policy under Requests.

To run the built app instead, as a release does:

```sh
bun run build    # apps/host/dist
bun run start    # cargo run --release -p octarr-engine: http://localhost:7575
```

It looks for the host app in `.`, `apps/host` and `../apps/host`, so it starts from the
repository root, from `engine/` and from the app package alike. Relative paths such as the default
`data` directory are taken from where you start it.

```sh
octarr                    # serve
octarr config check       # check the settings; prints every problem, exits 0 or 1
octarr healthcheck        # ask the running engine for /healthz over loopback; exits 0 or 1
octarr dev                # serve with a development server as the web process (`bun run dev`)
octarr dev config check   # check the settings for that
octarr --version
```

A few commands ask a running octarr over its API instead, with an API token. They read
`OCTARR_URL` and `OCTARR_TOKEN` (or `--url` and `--token`), never the config directory, print a
table, or the API's JSON with `--json`, and exit 0, or 2 to 5 for a usage error, no connection, a
refused token or a 404 (`octarr --help` has the list):

```sh
octarr status             # services, apps and the healer's counts
octarr incidents          # open incidents
octarr decisions          # the decision inbox
octarr actions --limit 20 # the action ledger
octarr timeline           # requests on their way to playable
octarr space              # what can be deleted, and why
octarr explain tv:41      # why an item is where it is
octarr completeness       # how much of what is wanted is there
```

The checks, from `engine/`:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

`cargo test` starts the real binary in front of a fake web process
(`crates/octarr-engine/tests/front_door.rs`). The Playwright suite runs through the engine: in
`apps/host`, `bun run e2e` builds the app and `engine/target/debug/octarr` and runs the suite
against them, and `E2E_ENGINE=<path>` names another binary.

## Settings

Environment variables. An empty value counts as unset. The engine checks all of them before it
does anything else, reports every problem together under `Invalid configuration:` and exits 1.

| Variable                          | Default                  | What it does                                                               |
| --------------------------------- | ------------------------ | -------------------------------------------------------------------------- |
| `OCTARR_HOST`                     | `127.0.0.1`              | Address or host name the engine listens on                                 |
| `OCTARR_PORT`                     | `7575`                   | Port the engine listens on                                                 |
| `OCTARR_DATA_DIR`                 | `data`                   | Folder for what octarr writes                                              |
| `OCTARR_DATABASE_PATH`            | `<data dir>/octarr.db`   | The engine's database file, when it should live outside the data folder    |
| `OCTARR_BACKUP_DIR`               | `<data dir>/backups`     | Folder for the daily backups of that database                              |
| `OCTARR_BACKUP_KEEP`              | `7`                      | How many of those backups to keep, 1 at least                              |
| `OCTARR_PUBLIC_ORIGIN`            | from the request         | URL browsers use, such as `https://octarr.example`. Set it behind a proxy  |
| `OCTARR_TRUST_PROXY`              | none                     | Addresses or networks of your proxies, comma-separated, such as `10.0.0.2` |
| `OCTARR_SETUP_TOKEN`              | random, logged           | Setup code for creating the first account. No spaces around it             |
| `OCTARR_METRICS_TOKEN`            | none                     | Bearer token for `/metrics` and the details of `/readyz`, 32 characters up |
| `OCTARR_WEB_PORT`                 | `7576`                   | Loopback port of the web process. Must differ from `OCTARR_PORT`           |
| `OCTARR_WEB_DIR`                  | the app package, if near | Folder the web process runs in                                             |
| `OCTARR_WEB_COMMAND`              | `bun src/start.ts`       | Command for the web process. One of your own runs through `/bin/sh -c`     |
| `OCTARR_WEB_STARTUP_TIMEOUT_MS`   | `60000`                  | How long the web process has to answer for the first time after a start    |
| `OCTARR_WEB_LIVENESS_INTERVAL_MS` | `10000`                  | How often the watchdog checks the web process; `0` turns it off            |
| `OCTARR_WEB_LIVENESS_TIMEOUT_MS`  | `5000`                   | How long a check waits for an answer, and a hung process for SIGTERM       |
| `OCTARR_WEB_LIVENESS_FAILURES`    | `3`                      | Checks in a row without an answer before the web process is restarted      |
| `OCTARR_EVENT_STREAMS_MAX`        | `256`                    | Event streams open at once, for everyone together, 1 at least              |
| `OCTARR_CONFIG_DIR`               | none                     | Folder of `*.toml` files that declare the apps. See below                  |
| `OCTARR_ACTIONS_REHEARSAL`        | `0`                      | `1` registers the head's rehearsal playbooks. See Actions and decisions    |
| `OCTARR_STORAGE_SENTINELS`        | none                     | Files, separated by `:`, that are there while the storage is mounted       |
| `OCTARR_NOTIFY_TOPIC`             | none                     | ntfy topic notifications go to. Unset: nothing is sent                     |
| `OCTARR_NOTIFY_TIMEZONE`          | UTC                      | Zone of the digest hour: an IANA name, such as `Europe/Berlin`, or a rule  |
| `OCTARR_NOTIFY_DIGEST_HOUR`       | `9`                      | Local hour, 0 to 23, the daily digest goes out at                          |

Relative paths become absolute against the engine's working directory.

## The database and the jobs

The engine keeps its state in one SQLite file, `OCTARR_DATABASE_PATH`. At boot it creates the data
folder when that is missing (for its owner only), opens the file, and applies the migrations the
file lacks, all before it listens and before the web process is started. When it can't, it prints
one line saying why and exits 1 with nothing running: a folder it can't write to, a file written by
a newer octarr, a recorded migration that has changed since.

Then the jobs start. The head has five:

| Job                   | Every | What it does                                                              |
| --------------------- | ----- | ------------------------------------------------------------------------- |
| `core/actions-watch`  | 15 s  | Marks an app that is down, or a storage sentinel that is gone, as an      |
|                       |       | outage the action kernel checks before it lets an action through          |
| `core/apps-health`    | 1 min | Asks every configured app for its version and checks its contract         |
| `core/db-maintenance` | day   | A verified copy of the database into `OCTARR_BACKUP_DIR`, then its upkeep |
| `core/job-runs-prune` | 6 h   | Deletes the oldest of the runs on record, which are rows of the same file |
| `core/sessions-sweep` | hour  | Deletes expired sessions, passkey challenges and API tokens, and revoked  |
|                       |       | tokens after 30 days                                                      |

A job runs an interval after its last run ended, give or take a tenth, and never in the first 30 s
after a boot. One that is overdue then, or has never run, runs once those 30 s have passed. Every
run is one line in the log with how it ended and how long it took, and a row in `job_runs`.

`octarr config check` reads the settings and the config directory and nothing else: it doesn't
open the database. It prints every app it found with its credential masked (`***`), or every
problem, and exits 1 on a problem.

## Apps and services

### The config directory

The apps octarr works with are declared in `OCTARR_CONFIG_DIR`, a folder of TOML files. Every
`*.toml` directly in it is read, in the order of their names, and merged; files whose name starts
with a dot are skipped. A folder rather than one file, because a mount of a single file goes
stale when an editor replaces it.

A link is followed while it stays in the folder, as in the folders Kubernetes mounts. A link that
leads out of it or to nothing, and a `*.toml` that is not a regular file (a folder, a pipe), are
problems of the version; a pipe is never waited on.

```toml
[[apps]]
kind = "sonarr"
name = "sonarr"
url = "http://sonarr.example:8989"
key_env = "SONARR_API_KEY"

[[apps]]
kind = "transmission"
name = "transmission"
url = "http://transmission.example:9091"
username = "octarr"
password_env = "TRANSMISSION_PASSWORD"

[services]
disabled = ["downloads"]
```

- **Kinds:** `sonarr`, `radarr`, `prowlarr`, `seerr`, `jellyfin`, `bazarr`, `qbittorrent`,
  `transmission`, `gluetun`, `flaresolverr` and `ntfy`. A name is a lower-case letter, then
  lower-case letters, digits and dashes, and unique across the files.
- **No secret in a file.** An app names the environment variable its key is in (`key_env`), or
  gives a user and the variable of the password (`password_env`). A key written in the file, a
  user or password in the URL, a query in the URL, a variable that is not set, a variable named
  `OCTARR_*` and one the web process is given (see [The web process](#the-web-process)) are all
  refused.
- **Merged.** The `[[apps]]` of every file make one list. `services.disabled` may be set in one
  file only.
- **Every problem at once**, each with its file. A problem never repeats a value that could be a
  secret: a syntax error gives its line, not the text around it.
- **No directory** is no apps: octarr runs, every service is off, and the Apps page says how to
  add one.

### Reload

The engine reads the folder at boot, on SIGHUP, and when it changes: it looks every 3 s. A
version with a problem is turned down: the running one stays, the problems go to the log once and
to the Apps page, and `octarr_config_reloads_total{outcome="rejected"}` counts it. A bad version
at boot leaves no apps rather than refusing to start, and `octarr_config_info` then has the hash
of that empty version. A good version replaces only the clients of
the apps it changed (kind, address or credential), turns services on and off to match, and starts
an app health check at once.

Each version has a hash: SHA-256 over the apps and the settings without any secret. Its first 12
digits are on the Apps page, in the log line of each reload, and in
`octarr_config_info{hash}`.

A change made while a version is read, the boot's included, is read again at the next look.

### Services

A service is a crate that depends on `octarr-core` and `octarr-tentacles`, never on another
service, and implements `octarr_core::service::Service`:

```rust
pub trait Service: Send + Sync + 'static {
	fn id(&self) -> &'static str;                        // `healer`: tables, metrics, API, pages
	fn title(&self) -> &'static str;                     // `Healer`
	fn needs(&self) -> Needs;                            // Kinds it can't work without, and uses
	fn migrations(&self) -> MigrationSet;                // Its own tables, run at every boot
	fn navigation(&self) -> Vec<NavEntry>;               // Under `/<id>/`, shown while it is on
	fn routes(&self, context: &Context) -> Result<Router, MountError>;  // At `/api/v1/<id>`
	fn jobs(&self, context: &Context) -> Result<Vec<Job>, MountError>;  // Run while it is on
	fn summary<'a>(&'a self, context: &'a Context, deadline: Instant)
		-> BoxFuture<'a, Result<Summary, SummaryError>>;                 // Its card on Home
}
```

The engine registers each in one line (`crates/octarr-engine/src/services.rs`):

```rust
registrar.register(octarr_healer::Healer)?;
registrar.register(octarr_downloads::Downloads)?;
```

- **On or off.** A service is on while every need is met and `services.disabled` doesn't name it.
  Off, its jobs don't run, it has no navigation entry, its API answers 404 with
  `{"error":"service_off","service":…,"message":…,"off":…}`, and its pages answer 303 to
  `/apps?service=<id>&…`, which says why. It turns on and off with each reload.
- **Kept apart.** A panic in a route is a 500 for that request only
  (`octarr_service_panics_total`), a job's panic is that run's, and a summary that fails, panics or
  misses its 3 s is shown as unavailable while the other cards are drawn. Summaries run on two
  threads of their own, apart from the ones that serve requests: a summary that holds its thread
  holds up other summaries at most. The collector stops waiting at the deadline and cancels the
  summary; one that cannot be cancelled is not started again until it ends. The log names the
  service, the route or the summary, and a class of error (`SummaryError::new("database")`); what
  a panic said is never logged, nor kept in `job_runs`, because it can quote what an app answered.
- **One configuration per request.** A request to a service's API, and a summary, is let in and
  served with the apps of one configuration: a reload meanwhile changes what the next one gets.
- **No reach-around.** The `Context` gives the service its own apps by kind, its own database
  tables, its own jobs and metrics named `octarr_<id>_…`. Every tentacle call a service makes is a
  read.
- **The database.** SQLite's authorizer checks every statement as it is compiled, so the cache of
  compiled statements is emptied whenever a connection passes from one owner to another. While
  the engine runs, a service reads and writes the rows of its own tables and nothing else: no
  schema change, no `ANALYZE`, no SQLite table (`sqlite_sequence`, `sqlite_stat1`). Its
  migrations create, change and drop tables of its own, read nothing outside its prefix, make no
  table from a query (`CREATE TABLE … AS SELECT`), and touch SQLite's tables only as SQLite's own
  bookkeeping of those changes; the schema outside the prefix is compared before and after, and a
  migration that changed it is rolled back.

`healer` needs a Sonarr or a Radarr and uses Prowlarr, Seerr, Jellyfin and Bazarr.
`GET /api/v1/healer/content` reads the mirrored content library. It accepts `tab`
(`movies`, `shows` or `anime`; without one, the first with a match), `status` (`issues` or any
title status), word search `q`, `page` and `per` (60 by default, at most 200). Titles with issues
come first. Counts cover each tab and status; series include episode status counts. `GET /api/v1/healer/content/{app}/{kind}/{id}`
reads a movie or a series with every episode, newest seasons first and specials last.
`GET /api/v1/healer/poster/{app}/{kind}/{id}` forwards a raster poster through the configured app
without exposing its key. Here `kind` is `movie` or `series`.

`GET /api/v1/downloads/active` reads live numbers for every transfer under way, and for five minutes
after for one that finished, with opaque references shared with the library, aggregate speeds and silent clients.
It gives the clients two seconds to answer while the Home library is open. The Home summary
continues to use cached answers.

`downloads` needs a qBittorrent or a Transmission. Each has a heartbeat job every 5 min, a status route
(`GET /api/v1/<id>/status`) and a placeholder page at `/<id>/`. A debug build also has
`GET /api/v1/healer/panic`, for the tests; a release build has no such route.

### The core API

Behind the gate, for a signed-in user. The types the app reads them with are generated from the
engine's structs (`bun run types`); CI fails when the checked-in files differ.

| Route                       | Answer                                                               |
| --------------------------- | -------------------------------------------------------------------- |
| `GET /api/v1/core/apps`     | Every app with its health, and what each service misses              |
| `GET /api/v1/core/services` | Every service, on or off and why, and the navigation                 |
| `GET /api/v1/core/home`     | Each service's summary, and the apps' health in a few numbers        |
| `GET /api/v1/core/config`   | The directory, its files, the hash, and the last turned-down version |

An app's health is whether it answered, its version, whether it is the app its client was written
for (contract drift), its last failure and when it was last checked. An app's address is shown as
its scheme, host and port. Its version is shown only when it reads like one (letters, digits and
`.-+_`, up to 64), and the rest of what it says without control characters, cut at 120.

## The web process

The engine starts the web process in a process group of its own and signals the whole group. Its
output passes through to the engine's.

It gets ten of the engine's variables, by exact name: `PATH`, `HOME`, `TMPDIR`, `TZ`, `LANG`,
`LC_ALL`, `LC_CTYPE`, `NODE_ENV`, `SSL_CERT_FILE` and `SSL_CERT_DIR`. No other variable reaches
it: not an app's credential, whatever it is named and whenever a version starts to name it, and
no setting that makes the runtime load other code (`NODE_OPTIONS`) or act otherwise (`BUN_*`).
And it gets these:

| Variable               | Value                            |
| ---------------------- | -------------------------------- |
| `OCTARR_ENGINE_SECRET` | 32 random bytes as hex, per boot |
| `OCTARR_ENGINE_URL`    | `http://127.0.0.1:<OCTARR_PORT>` |
| `OCTARR_HOST`          | `127.0.0.1`                      |
| `OCTARR_PORT`          | `<OCTARR_WEB_PORT>`              |

The web process opens no database and reads no other setting. The secret and the URL are all it
needs: with them it knows its requests come from the engine, and where to ask when a form is
posted. Started without them it says to start the engine instead and exits 1.

- **Boot.** A web process that exits before it first answers `/healthz` is a boot failure: the
  engine exits with its code. So is one that runs but has not answered within the startup timeout:
  the engine stops it with SIGTERM, kills it if it is still there after 10 s, and exits 1. So is a web port that something
  else holds.
- **Restart.** After that, an exit is followed by a restart: 500 ms later, then doubling up to
  30 s, and from 500 ms again once a process stayed up for a minute. A restarted process has the
  startup timeout to answer too, and is stopped and started once more when it doesn't.
- **Watchdog.** Once the web process has answered, the engine asks it for `/healthz` on a new
  connection every interval. After the configured number of misses in a row it is stopped
  (SIGTERM, then SIGKILL after the timeout) and restarted like one that exited.
- **Meanwhile** every page gets 503 with `Retry-After: 5` and a small page that reloads itself.

## Accounts and sign-in

Accounts, sessions, passkeys and their challenges are tables of the engine's database
(`crates/octarr-core/src/auth`, migration `0002`). Passwords are argon2id hashes, checked off the
async threads. A session is a random token in the `octarr_session` cookie (`HttpOnly`,
`SameSite=Lax`), of which only the SHA-256 is stored. It lasts 30 days from its last use, moved
forward at most once an hour. The cookie is `Secure` when browsers reach the site over https:
that is what `OCTARR_PUBLIC_ORIGIN` says when it is set, and the scheme the request came over
when it isn't. A form, a passkey and a renewal all set it by that one rule.

### The gate

Every request but `/healthz`, `/readyz` and `/metrics` passes the gate before it reaches a route
of the engine or the web process. In this order:

1. A path that could be read two ways is refused with 400, whoever asks (see below).
2. A body that declares more than 256 KiB is refused with 413. One that doesn't say is cut off
   at the limit as it streams (see Requests).
3. Under `/api/v1/`, a request with an `Authorization` header is judged by its API token alone
   (see API tokens), and the steps below don't apply to it.
4. A write (anything but `GET`, `HEAD` and `OPTIONS`) from another site is refused with 403. The
   site is `OCTARR_PUBLIC_ORIGIN` when that is set, else the `Host` the request was sent to.
5. The session cookie is looked up.
6. With no account yet, every page goes to `/setup` (303). With one, `/setup` goes to `/`, or to
   `/login` for a signed-out visitor.
7. A signed-out visitor gets `/login`, `/setup` and the two endpoints of the passkey button.
   Any other page answers 303 to `/login?next=<the page>`, and anything under `/api/` answers 401
   in JSON, never a redirect. A page asked for with `Oc-Fragment: 1` (a live region fetching its
   fragment) answers 401 with an empty body instead of the redirect.
8. A signed-in visitor of `/login` goes on to where `next` points, when that is a path of this
   site.

The gate decides by the path, and the web process routes by the path too, after it has tidied
it: Astro resolves `.` and `..` segments (written plainly or as `%2e`), turns a backslash into a
slash, decodes escapes until none is left, and takes `//` for `/`. So `/_astro/../settings` is an
asset to one and a page to the other. The gate takes only a path both read alike
(`crates/octarr-core/src/auth/canonical.rs`): it starts with `/` and has no empty, `.` or `..`
segment, no backslash, no control character, and no escape of a character that reads the same
unescaped (a letter, a digit, one of `-._~!'()*`), of a slash, a backslash, a percent sign or a
control character. What has to be escaped still may be: a space, `?`, `#`, anything outside
ASCII, as long as the escapes spell UTF-8: an overlong form, a lone continuation byte, a
surrogate or a sequence cut short is refused. One slash at the end names the same page to both,
so `/login/` is `/login` to the gate. Where a sign-in leads (`next`) passes the same check, and
is the home page when it fails it.

Built assets (`/_astro/`) pass without a session: the sign-in page needs them, and they hold
nothing private. Under `octarr dev` a development server's modules pass the same way, and
nothing else it would serve (`crates/octarr-core/src/auth/dev.rs`). A development server reads
any file it is asked for: by its place on the disk (`/@fs/`), by a module's name tried as a path
under the directory it runs in (`/@id/`), by a path under that directory, and through whatever
links lead there. So a signed-out request passes only when it is

- one of three modules the pages ask for by a name of the server's own, matched whole:
  `/@vite/client`, `/@id/__x00__astro:toolbar:internal` and
  `/@id/astro/runtime/client/dev-toolbar/entrypoint.js`; or
- under `/@fs/`, `/@id/`, `/src/` or `/node_modules/`, and the file it names is there and is, as
  the disk resolves it, inside the workspace and in a `src` or `node_modules` directory of it.
  The workspace is found as the development server finds it: the nearest folder up from the web
  directory with a `package.json` whose `workspaces` JavaScript takes for true (or a
  `pnpm-workspace.yaml` or `lerna.json`), else the web directory. Only the directories between
  that root and the file count, so a checkout under `~/src` makes nothing source, and a link
  counts for where it leads: into a package of the workspace it does, into another checkout it
  doesn't.

The database is never such a file: not the one at `OCTARR_DATABASE_PATH`, not what SQLite keeps
beside it (`-wal`, `-shm`, `-journal`), nothing in `OCTARR_BACKUP_DIR`, whatever they are called
and by whatever link or second name they are reached, and no other file named like a database
(`.db`). For a file with more than one name, the backup directory is read at each request, so a
backup the job writes later is known too. That walk follows no link, goes four folders down and
reads 4096 entries at most; where it can't see everything, the file is refused. So is every
file while the backup directory is there but can't be looked at (only a backup directory that
doesn't exist holds no backups), and every file that starts as a SQLite database or write-ahead
log does, or can't be read to tell: a copy or a renamed backup gives itself away by nothing
else. An escape of
`;?:@&=+$,#` in such a path is refused too: the server's handlers disagree on which file it
names.

That still opens the source tree to whoever reaches the port, so `octarr dev` refuses to start
unless `OCTARR_HOST` is a loopback address, `OCTARR_TRUST_PROXY` is unset and
`OCTARR_WEB_COMMAND` is a command of your own, not the built app's. The development server's own
port has none of these rules: it is on loopback, for the engine. An upgrade of Astro or Vite
that changes what the sign-in page asks for by name shows as a module missing on that page,
signed out: add the name to the list in `dev.rs`.

Everything else leaves with `Cache-Control: private, no-store`, and so does every HTML response,
whatever path it answered and whoever wrote it: the engine sets it with the page policy. For a signed-in request the engine
adds `X-Octarr-User` on the way to the web process: the user's id, username and role as JSON, in
base64url.

A route of the engine or of a service asks who is there with an extractor:
`octarr_core::auth::Session` (401 when signed out), `Option<Session>`, `Admin` (403 for anyone
else) and `Client` (the address, scheme and browser the engine settled on).

### Forms and passkeys

The pages draw the forms and handle their own posts, and ask the engine what to make of them:
`packages/core/src/server/engine.ts` posts to `/internal/auth/sign-in`, `set-up`,
`change-password`, `sign-out` and `passkeys` at `OCTARR_ENGINE_URL`. The engine answers with a
typed result and the `Set-Cookie` lines for the page to relay. `/internal/` exists only for a
request that carries the secret: any other gets 404, and the path is never proxied. These calls
skip the gate's origin rule, which is about browsers. With the secret, and only there, the engine believes the visitor's address, scheme and browser as the web
process passes them back.

- **Sign-in.** Five attempts in 15 minutes for one username from one address, counted in memory
  before the password is checked. An unknown username costs the same time as a wrong password.
  The session opens in the same transaction that sees the hash it verified is still the stored
  one.
- **Setup.** The first account, behind the setup code: `OCTARR_SETUP_TOKEN`, or a random one that
  is logged at boot on a line that begins with `[setup] `. One transaction, so of several callers
  one makes the account.
- **A password change** replaces the hash only when it is still the one that was checked, and
  ends the user's other sessions in the same transaction.

The browser's passkey calls come to the engine directly: `POST /api/passkeys/registration/options`
and `/verify`, `/api/passkeys/authentication/options` and `/verify`, and `/api/passkeys/remove`
(a form). WebAuthn is [`webauthn-rs`](https://github.com/kanidm/webauthn-rs): pure Rust, so the
musl image builds it with no OpenSSL. Passkeys are discoverable, user verification is required and
no attestation is asked for. The relying party is the host of `OCTARR_PUBLIC_ORIGIN`, else of
`Host`. It has to be a domain: `localhost` works over plain HTTP, an IP address does not.

A challenge is used once, lasts five minutes and is bound to the browser by the
`octarr_passkey_challenge` cookie. Sign-in challenges are capped in number, and a registration
challenge is never evicted for one; a session has one pending registration at a time. An account
holds 20 passkeys. Each use moves the passkey's counter by compare-and-set. Why an answer was
refused goes to the log, quoted and cut at 200 characters, and never to the browser.

## Events

Something that changes what a page shows says so on the event bus, `octarr_core::events`:
`events.publish(["core.sessions"])`. A topic is dot-separated words of lower-case letters, digits
and dashes, each starting with a letter, 64 characters at most; the first word is the owner
(`core`, `healer`, `downloads`). Publishing never waits and never fails: a topic that isn't one is
logged and dropped. The head publishes `core.sessions` when a session opens or ends, `core.jobs`
when a job run ends, `core.apps` when a configuration of the apps runs or is turned down and after
every probe of them, and `core.test` from the button on `/account/events`. Home and Apps listen to
`core.apps`, Home to `core.jobs` too.

Every publish moves one number, the version, up by one. Topics published within 150 ms of each
other go out as one change, with the version of the last. Each boot counts itself in the database
and starts the version at that count times 2^32, so a version never comes back after a restart
and stays a number JavaScript holds exactly. Every request the engine forwards to the web process
carries it in `X-Octarr-Events-Version`, and the app's layout writes it as
`<meta name="oc-live-version">`, so a page knows what it was drawn from.

`GET /api/v1/events` is the stream, for a signed-in browser or an API token with `read`, over
HTTP/1.1 or HTTP/2. It is an engine route, never proxied. It answers `text/event-stream` with `Cache-Control: private,
no-store` and `X-Accel-Buffering: no`, and the engine never compresses it:

```
event: hello
data: {"version":17179869184}

event: change
data: {"topics":["core.sessions"],"version":17179869185}

: ping

```

`hello` comes first, with the version as the stream opened, and never a ping before it. A
`change` says which topics changed and the version after them; it never carries the data, a region
fetches its fragment again. Versions only grow, and no change the `hello` already counts follows
it. `: ping` comes after 20 s with nothing else. There is no `retry:` and no `id:`: a stream that
breaks is opened again and starts with a new `hello`, and a page that missed something fetches
once. A page whose first `hello` is ahead of its `oc-live-version` missed a change between its
render and its stream, and its regions fetch once too.

- Signed out it is 401 in JSON, never a redirect. The stream subscribes before it checks the
  session a last time, so a session that ended after the gate looked gets 401 too. Signing out, a
  password change, an ended session and a revoked token close the stream in about 150 ms, even
  when the request that did it was cancelled once the database had it; a session or token that
  runs out by itself closes at the next ping, 20 s at most. A check the database can't answer
  within 5 s closes the stream: it can't be shown to be allowed.
- A stream the engine closes sends nothing more, what was queued included, and gives its place
  back at once.
- Each stream queues 8 messages. One that falls further behind is closed, and the page opens it
  again and fetches once.
- One session or token may have 8 streams open, and all of them together `OCTARR_EVENT_STREAMS_MAX`. Past
  either the answer is 429 with `Retry-After: 10`. A stream holds its place until its connection
  ends.
- When shutdown begins every stream ends at once and a new one gets 503 with `Retry-After: 5`.

The events page asks for the version and the open streams at `/internal/events`, and publishes its
test topic at `/internal/events/test`; both are for an admin.

`/metrics` has `octarr_event_streams_open` and `octarr_event_stream_closes_total` by `reason`:
`client` (the browser went away), `overflow`, `ended` (the session did, or couldn't be checked),
`shutdown` and `aborted` (the stream's task ended without saying). A close is counted as the
response's body goes, however it goes.

## API tokens

A script outside the browser signs in with an API token, and only under `/api/v1/`. An admin makes
one on Account › API tokens (`/account/tokens`), with a name, its scopes, how long it lives (7
days to a year, or until it is revoked) and, optionally, the agent it is for: lowercase letters,
digits, `.`, `_` and `-`, up to 64. Tokens of one agent are one proposer to the action kernel; a
token without one is an agent of its own. The token reads `oct_<id>_<secret>`: 16 hex digits that
name it, then 32 random bytes in base64url. It is shown once; the database keeps the id and the
SHA-256 of the secret. Making and revoking one is logged with who did it and the token's id, never
the secret. An admin has at most 100 tokens that are neither revoked nor expired. The form that
makes one answers with a redirect, and the page it leads to shows the token once, from the web
process's memory, to the session that made it: a reload makes no second token and shows none.

| Scope     | What it allows under `/api/v1/`                                             |
| --------- | --------------------------------------------------------------------------- |
| `read`    | `GET` and `HEAD`                                                            |
| `act:a1`  | Any other method, and actions of the first tier: harmless to repeat or undo |
| `act:a2`  | Actions of the second tier, which change what an app keeps                  |
| `approve` | Approving an action that waits for a person                                 |

A new token has `read` and `act:a1` unless told otherwise. Send it as `Authorization: Bearer
<token>`. Such a request is judged by the token alone: a cookie beside it is ignored, so a bad token
is 401 even next to a good session, and the origin rule is skipped (a browser can't send another
site this header without asking first, and octarr allows no asking). The path and body-size rules
still apply. Before any route, `GET` and `HEAD` need `read` and every other method `act:a1`; a route
asks for more with `octarr_core::auth::RequireScope`, and finds who asked with `Principal` (a
session or a token, with an id for a ledger). A path no route of the engine takes is 404: the web
process never sees a token request.

A token never gets a session, so it can't reach what needs one: the pages, `/internal/`, the
passkey routes, and managing tokens, accounts or sessions. Tokens work under `/api/v1/` with its
slash: `/api/v1` itself is outside. Outside, the header opens nothing and the cookie decides,
except that a request with both an API token and a session cookie is refused with 400
`token_out_of_place`, so it never seems to act as the token while acting as the session.
`Authorization` never reaches the web process.

Refusals are JSON, `{"code": "…", "message": "…"}`, with a `code` to branch on:

| Status | `code`               | When                                                                              |
| ------ | -------------------- | --------------------------------------------------------------------------------- |
| 400    | `token_out_of_place` | An API token and a session cookie together, outside `/api/v1/`                    |
| 401    | `invalid_token`      | No such token, a secret that isn't its, or not a bearer token at all              |
| 401    | `token_revoked`      | The token was revoked                                                             |
| 401    | `token_expired`      | The token expired                                                                 |
| 403    | `missing_scope`      | The token lacks a scope, named in `scope`                                         |
| 404    | `not_found`          | No route of the engine takes the path                                             |
| 429    | `too_many_attempts`  | Five tokens that opened nothing from one network in 15 minutes; see `Retry-After` |

The 401s carry `WWW-Authenticate: Bearer error="invalid_token"`. A secret is compared in constant
time, and one under an unknown id costs the same work: the lookup reads the stored hash alone, and
the rest of the token only once the secret matched. Only failures count toward the limit, by
network: an IPv4 address, or the `/56` of an IPv6 one. Each check counts as a failure from before
the lookup until it passes, so requests sent together can't all slip past. The limiter remembers
10 000 networks at most, and never forgets one that has to wait or has a check under way to make
room: when all of them do, a new one gets 429 for a minute. A
token's `last used` is written at most once a minute, after the answer. Revoking takes effect at
once, and an event stream opened with the token ends with it. `/metrics` counts the requests as
`octarr_api_token_requests_total` by `result`: `ok`, `unknown`, `revoked`, `expired` and `scope`.

The page asks the engine at `/internal/auth/tokens`, `tokens/create` and `tokens/revoke`, for an
admin's session only.

## Actions and decisions

octarr reads freely and changes an app only through the action kernel in the head
(`octarr_core::actions`). A service's playbook, a button on a page and a script with an API token
all ask it the same way, and every write a tentacle makes takes a `&WritePermit` that only the
kernel can mint: after every guard passed a second time, in the same transaction that moved the
action from `pending` to `executing`. A permit is lent to the one call it was minted for; it can't
be built, cloned or kept. It names the service, the playbook, the operation, the app it may write
to and the target, and allows as many requests as the playbook declared. Each write request spends
one use of it, and a request can't be cloned or sent twice: a client refuses a write for another
operation, app or target, or one more than the permit allows. Every write names its target, an
addition too: a magnet link by the torrent hash it names, a torrent or NZB file by the SHA-256 of
its bytes (`download::magnet_target`, `torrent_file_target`, `nzb_target`, which the caller uses
too, with `download::parse_magnet`). A link is one `magnet:?` query with no fragment, whitespace
or control character, every parameter of which is read percent-decoded, as a client reads it; one
with a parameter that can't be decoded, a hash that can't be read, two hashes that differ, or
another kind of exact topic is never sent. What is sent is the link as read: its one hash per
kind, then its other parameters as they came.

Every action has a class, which says who may let it run:

| Class | What it is                                        | Who lets it run                    |
| ----- | ------------------------------------------------- | ---------------------------------- |
| `a0`  | A report: nothing changes                         | Recorded, never sent               |
| `a1`  | Harmless to repeat or undo                        | The kernel; a token needs `act:a1` |
| `a2`  | Changes what an app keeps, within a bound         | The kernel; a token needs `act:a2` |
| `a3`  | Deletes or replaces something, or can't be undone | An owner, through a decision       |
| `esc` | Something octarr shouldn't decide                 | An owner, through a decision       |

A playbook that replaces something reads from the app what it would replace, before it runs and
again just before the call; a proposal can't say it. A replacement of a file of the library,
whether or not there is a recycle bin, and one of a transfer with no recycle bin to bring it back
from, are treated as `a3` and destroy something. A transfer that goes to a recycle bin keeps its
class and destroys nothing. A downgrade is refused, whatever its class, and so is a replacement
whose list the app can't give. When what the app lists changed after an owner approved, or the
action now destroys something where the approval destroyed nothing (a recycle bin switched off
since), the owner is asked again, about what the app lists now; a restart that runs an approved
answer checks the same.

An action that destroys something always waits for an owner and is confirmed again, whatever its
class, the mode or the rules say.

**Modes.** A fresh install observes: every action is written to the ledger as a `shadow` and
nothing is sent. An admin switches on the Ledger page between `observe`, `assist` (the kernel
lets an `a1` that destroys nothing run, and `a2` and `a3` wait for an owner) and `auto` (the kernel
lets `a1` and `a2` run). A service or a single playbook
can be given `off`, `observe`, `assist` or `auto` too, which only narrows the global mode: the
narrowest of the three applies.

**Guards**, in the order they apply, each recorded with the action it stopped:

- An action names one concrete thing (`{"kind": "download", "id": "<hash>"}`), never a pattern, a
  wildcard or "all". A bulk request is up to 50 such items, each judged on its own.
- A Never rule for the target refuses it. An Always rule lets an action that destroys nothing run
  without asking where the mode would ask; it never stands in for an `a3`, a confirmation or an
  escalation. Only an admin, signed in, keeps a rule or takes one away (on the Ledger page), and
  its scope comes from the playbook, never from the proposal.
- A caller may let run only what its authority covers: `act:a1` covers `a1`, `act:a2` covers `a2`,
  a signed-in admin both. Anything above waits for an owner, whatever the mode or the rules say.
- An `esc` is never sent: the owner is told, with nothing to approve.
- Safe mode blocks everything from `a1` up. It latches: an admin engages it with a reason, and the
  kernel engages it itself when a check after an action finds something it must not leave, or a
  sentinel goes missing. Only an admin, signed in, clears it; no token can.
- While an app a service needs is down or a storage sentinel is gone, actions from `a2` up,
  destructive ones and retries wait, so nothing is struck while the evidence is missing.
- Budgets per class: `a1` 60 an hour and 300 a day, `a2` and `a3` 10 an hour and 30 a day. Only
  what was sent counts. The 11th `a2` in an hour is blocked.
- A playbook may try one target 3 times; the next attempt becomes an escalation, and an owner's
  `reset_attempts` answer, given by an admin on the decisions page, starts the count again. A
  success, an undo or what was done already starts it again too.
- A batch that names more than 10% of a library waits for an owner, a batch of one included.
- A check before the call: the action may be done already, or the app may refuse it.

Safe mode, the outages, the modes, the budgets and the attempts are read again in the transaction
that moves the action to `executing`, so a change while the check before the call ran still
stops it. What was blocked is recorded and not counted.

Before the call the kernel asks the playbook for a snapshot of what it is about to change and
writes it with the action; an undo restores that snapshot and nothing the call returned, and a
restart keeps it. After the call it reads the app back. What
landed is `succeeded`; what wasn't sent, or didn't land, is `failed`; an error that may have
reached the app, and what can't be read back yet, is `needs_reverify`, which a job reads back every 30 s and a boot
reads back before anything new. An action interrupted between `pending` and its answer is read back
the same way, never sent again. An undo is an action of its own, through the same guards, with the
app read before it; one undo per action is reserved before anything is sent. A playbook declares
the operation that undoes it (`Playbook::undone_by`, such as a `resume` for a `pause`) and whether
that destroys something; the undo's permit allows that operation, and an undo that destroys
something is taken only from an admin on the Ledger page, who confirms it (`undoDestroys` on the
action says so). A playbook that declares none is undone with its own operation, and its undo
destroys as much as the action did. A check that finds
something it must not leave engages safe mode in the same transaction that records it.

The ledger keeps every row: no row is deleted, what was asked is never changed, and a row only
moves forward (`pending` to `executing` to `succeeded`, `failed` or `needs_reverify`, and
`succeeded` to `undone`). The Ledger page (`/ledger`) lists it, newest first, with the switches.

**Decisions.** An action that needs an owner waits in the inbox (`/decisions`) with fixed choices,
a deadline (7 days unless the proposer says otherwise) and a default that changes nothing, which
applies at the deadline. An escalation only tells: its one choice is to acknowledge it. An answer
can be kept as an Always or Never rule for that playbook and target. Whoever proposed an action
can't answer its decision, nor can another token of the same agent: a token names its agent when
it is made (`agent`), and tokens of one agent are one proposer whichever admin made them. An
approval and the intent to run it are written in one transaction, against the clock read inside
it, before the deadline; the intent is settled with the action's row whatever its outcome. A boot
first looks for the storage sentinels and then runs what was approved and not yet run, once. An
answer that destroys something is taken only from an admin signed in on the decisions page, who
confirms it again, by a dialog with scripts and by the page without. `reset_attempts` too is taken
only from an admin on the page, without a second confirmation. A token's answer to either is
refused.

Every notification is written to an outbox first: a new decision, the reminders after 24 and 72
hours and then weekly while the deadline is ahead, and the default at the deadline. The sweep
reads the clock once the database's writer is its own, so one that waited past a deadline applies
the default and sends no reminder. An `a1` or `a2` decision that destroys
nothing gets one-tap links in its notification: `/decisions/one-tap?token=…`, signed with a key the
database keeps, which show what they answer and answer it once, for a signed-in admin. The proposer
never gets them.

The `core/notify` job hands the outbox to the notifier every 30 seconds, and the notifier to the
first ntfy app by name, on `OCTARR_NOTIFY_TOPIC`, with links under `OCTARR_PUBLIC_ORIGIN`. A new
decision and its first two reminders go out at once; the weekly reminders and the defaults wait for
the daily digest at `OCTARR_NOTIFY_DIGEST_HOUR` in `OCTARR_NOTIFY_TIMEZONE`. A notification is
marked sent once ntfy took it; a line of the digest only once ntfy took the digest, so a restart or
a reload before the digest's hour keeps it for that digest. A message shows none of the apps'
credentials, the user names they sign in with nor the topic, and its buttons only open pages: the
decision inbox, and the one-tap page of each answer that has a link. Without a topic, a public
origin or an ntfy app, nothing is sent and the outbox keeps what it holds. One ntfy could not take
is tried again after a minute, then after twice as long each time up to an hour, while the ones
after it go out. Once the engine begins to stop, the job starts no new message.

Changes publish `core.actions` and `core.decisions` on the event stream. `/metrics` counts
`octarr_actions_total` by service, class, playbook and result, and `octarr_action_permits_total`,
and shows `octarr_safe_mode` and `octarr_decisions_waiting`.

| Route                                        | What it does                                                                          | Who                              |
| -------------------------------------------- | ------------------------------------------------------------------------------------- | -------------------------------- |
| `GET /api/v1/core/actions`                   | The ledger (`service`, `class`, `status`, `limit`)                                    | `read`                           |
| `POST /api/v1/core/actions`                  | Proposes `{"service", "items": [proposal, …]}`                                        | `act:a1`, `act:a2` for an `a2`   |
| `GET /api/v1/core/actions/{id}`              | One action                                                                            | `read`                           |
| `POST /api/v1/core/actions/{id}/undo`        | Undoes an action that succeeded; `{"confirmed"}` on the page                          | `act:a1` or `act:a2`; `a3` owner |
| `GET /api/v1/core/actions/mode`              | The modes, safe mode, the budgets, the playbooks and the rules                        | `read`                           |
| `POST /api/v1/core/actions/mode`             | `set_mode`, `set_playbook_mode`, `engage_safe_mode`, `clear_safe_mode`, `remove_rule` | An admin, signed in              |
| `GET /api/v1/core/decisions`                 | What waits, and what was decided                                                      | `read`                           |
| `GET /api/v1/core/decisions/{id}`            | One decision                                                                          | `read`                           |
| `POST /api/v1/core/decisions/{id}/answer`    | `{"choice", "remember", "confirmed"}`                                                 | `approve`                        |
| `GET /api/v1/core/decisions/notifications`   | The notification outbox, with its one-tap links                                       | An admin, signed in              |
| `GET`, `POST /api/v1/core/decisions/one-tap` | What a one-tap token answers; answers it                                              | A signed-in session              |

A proposal is `{"playbook", "target", "description"}`, with optional `params` (what the playbook
needs), `ask` (prepare a decision even where the class would let it run), `observe` (only shadow
it, whatever mode its playbook is in when it is judged; one switched off, or under a never rule,
is still blocked) and `decision` (`{"title", "summary",
"incidentKey", "deadlineSeconds"}`). Each item answers with its `result`: `shadow`,
`blocked` (with the `guard`), `needs_decision` or `escalated` (with the `decisionId`),
`already_done`, `succeeded`, `failed`, `unverified` or `refused`.

Refusals use the API's JSON: 422 `not_concrete`, 404 `unknown_playbook` or `not_found`, 400
`invalid`, 403 `owner_only`, `proposer_cannot_answer`, `not_an_owner`, `page_only` or
`one_tap_refused`, and 409
`already_answered`, `confirmation_required`, `not_undoable` or `undo_in_flight`. The pages write
through the same handlers under `/internal/core/actions/` and `/internal/core/decisions/`.

A build with the `e2e-rehearsal` feature of `octarr-engine` has five playbooks under `core` that
act on nothing outside the engine (`rehearse-a1`, `rehearse-a2`, `rehearse-a3`, `rehearse-replace`
and `rehearse-esc`), so every guard and page can be tried without an app. The end-to-end suite
builds with it and registers them with `OCTARR_ACTIONS_REHEARSAL=1`; any other build refuses to
start with that set.

## Requests

What the gate lets through and no route of the engine takes goes to the web process over
HTTP/1.1, with bodies streamed both ways. Clients may speak HTTP/1.1 or HTTP/2 without TLS; ending
TLS is the job of a reverse proxy in front.

- Hop-by-hop headers are dropped in both directions, `Upgrade` among them: there are no WebSockets.
- `Host` passes through unchanged (from `:authority` for an HTTP/2 client).
- `Authorization` and every `X-Octarr-*`, `X-Forwarded-*` and `Forwarded` header a client sent
  are removed. The engine
  then adds `X-Octarr-Engine` (the secret), `X-Octarr-User` (when signed in),
  `X-Octarr-Events-Version` (see Events), `X-Octarr-Nonce` (see below), `X-Forwarded-For` (one
  address), `X-Forwarded-Proto` and `X-Forwarded-Host`.
- No `X-Octarr-*` header leaves with a response of the web process: they are the engine's to
  send it, and one that came back would carry the secret or the user out.
- A request body over 256 KiB gets 413. The app's adapter has the same limit
  (`packages/core/src/server/body-limit.ts`), and a test fails when the two differ. One that
  declares its size is refused before the web process hears of it. For one that doesn't (chunked,
  or HTTP/2 without a length) the rule is: a body above the limit is never forwarded; the 413 is
  sent when the app was still reading. The engine doesn't hold a body back to measure it first, so
  when the app answered without waiting for the body (a redirect, a refusal), the client gets that
  answer. The app gave it without the bytes it was never sent.
- A request whose `Connection` field isn't a list of header names gets 400: the engine can't tell
  which headers it was asked to drop.
- Every response, the engine's own and the web process's, leaves with
  `Referrer-Policy: same-origin`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`,
  `Cross-Origin-Opener-Policy: same-origin`, `Cross-Origin-Resource-Policy: same-origin` and a
  `Permissions-Policy` that turns off the camera, microphone, location, motion sensors, payment
  and USB, and keeps passkeys (`publickey-credentials-create` and `-get`) to octarr's own origin.

### Content-Security-Policy

The engine writes the policy on every HTML response, its own pages and the web process's, and
drops any `Content-Security-Policy` or `Content-Security-Policy-Report-Only` the web process sent.
A `<meta>` policy in a page can only add to the header's, so the web process can make a page
stricter and never looser. On a page of the web process, signed in or not:

```text
default-src 'none'; script-src 'self' 'nonce-<n>'; style-src 'self' 'nonce-<n>';
img-src 'self' data:; font-src 'self'; connect-src 'self'; manifest-src 'self';
form-action 'self'; base-uri 'none'; frame-ancestors 'none'; frame-src 'none'; object-src 'none'
```

- `<n>` is 16 random bytes in base64, new for every page, sent to the web process in
  `X-Octarr-Nonce` and named in that response's policy only. Pages are `no-store`, so a nonce is
  never served twice. A nonce a client sends is removed with its other `X-Octarr-*` headers.
- The app's layout writes it in `<meta property="csp-nonce" nonce>`. The component SDK reads it
  there and puts it on the `<style>` it writes. Everything else ships as files: Astro inlines no
  stylesheet (`inlineStylesheets: 'never'`) and Vite no asset (`assetsInlineLimit: 0`), and the
  app writes no inline script or `style` attribute.
- The engine's own "starting" page, and the same page when the web process can't be reached
  (502), has no nonce and no script: its one inline style is named by its hash, and it reloads with `<meta http-equiv="refresh">`. JSON, the event stream and files
  get no policy.
- Under `octarr dev` the development server needs three things more, and gets nothing else:
  `style-src 'self' 'unsafe-inline'` (Vite injects every imported stylesheet inline; the nonce
  leaves `style-src`, as it would switch `'unsafe-inline'` off), `connect-src` adds
  `ws://localhost:<web port>` and `ws://127.0.0.1:<web port>` for the reload socket, and
  `worker-src 'self' blob:` lets Vite's client wait for a restarted server in a worker it makes
  from a blob. Scripts keep the nonce. Astro's development toolbar is off, as it configures itself
  with an inline script that has no nonce.
- There is no reporting endpoint. A violation shows in the browser's console, and the end-to-end
  suite fails on one (`apps/host/tests/e2e/policy.spec.ts`).

### Health and metrics

| Route      | Answer                                                                          |
| ---------- | ------------------------------------------------------------------------------- |
| `/healthz` | 200 when the engine is up, whatever the web process does                        |
| `/readyz`  | 200 when the web process has answered and the database answers a read, else 503 |
| `/metrics` | Prometheus text. See who may read it below                                      |

With the metrics token `/readyz` answers in JSON, with each check by name. The engine asks the
database for a trivial read every 5 s and `/readyz` reports the last answer, so it can be that
much behind.

`/metrics` has `octarr_build_info`, `octarr_http_requests_total` and
`octarr_http_request_duration_seconds` (both by route class and status class, never by path),
`octarr_web_up` and `octarr_web_restarts_total`. For each job, by `owner` and `job`, it has
`octarr_job_runs_total` (by `outcome` too: `succeeded`, `failed`, `timed_out`, `panicked` or
`stopped`), `octarr_job_last_run_timestamp_seconds`, `octarr_job_last_duration_seconds` and
`octarr_job_running`. `octarr_database_size_bytes` is the database file with its write-ahead log.
`octarr_app_up` and `octarr_app_contract_drift` are by `app` and `kind`; `octarr_service_enabled`
and `octarr_service_panics_total` by `service`; `octarr_config_reloads_total` by `outcome`
(`applied` or `rejected`), and `octarr_config_info` is 1 with the running version's `hash`.
The event streams have their own two (see Events), and API tokens one (see API tokens).
Other crates register their series in the same registry (`octarr_core::metrics::Registry`).

## Shutdown

On SIGTERM or SIGINT, in this order. SIGHUP doesn't stop octarr: it reloads the config directory.

1. Stop accepting, and let the requests in flight finish: up to 10 s. The web process stays up
   for them, but one that ends now is not started again. Event streams end at once, so they
   don't hold the step up. The step is over once every connection has ended.
2. Stop the web process with SIGTERM, kill it if it is still there after 10 s, and wait for the
   kill to take: 12 s at most for all of it. One the watchdog was already stopping is killed at
   once.
3. Run the last steps, which close what the boot opened, up to 6 s for all of them: stop the
   jobs, where a run in progress gets 2 s to finish and is cut after that, then close the
   database. Nothing else has the file open by then, so the close checkpoints the write-ahead log
   and leaves one file.

That is under 30 s in the worst case, so give a container that long to stop. A second signal skips
the wait of the step in progress. The exit code is 0 after a clean stop, and 1 when the web process
had to be killed, when the database could not be closed cleanly, or when the last steps ran out of
time.

## Trust model

- **The engine is the only way in.** The web process listens on loopback and answers nothing
  without the secret in `X-Octarr-Engine`: the app's middleware refuses with 403, `/healthz`
  included. With the secret it takes the engine's word for who is signed in (`X-Octarr-User`),
  and the engine removes that header from whatever a client sent. The secret is made at boot, lives in memory and in the web process's environment, and
  is never logged. Static files the adapter serves without the middleware are the exception, and
  hold nothing private.
- **The client's address is settled once.** It is the socket peer, unless the peer is in
  `OCTARR_TRUST_PROXY`: then it is the nearest `X-Forwarded-For` hop from the right that isn't a
  trusted proxy. The web process gets exactly that one address and trusts only the engine for it.
  Sign-in limits and the log use the same address.
- **The scheme** in `X-Forwarded-Proto` is `https` when `OCTARR_PUBLIC_ORIGIN` is https or when a
  trusted proxy said so, else `http`. Of a list in that header the engine believes the last
  element, the one the nearest proxy wrote. So a trusted proxy must set `X-Forwarded-Proto` or
  append to it: one that passes the client's header through unchanged lets the client choose.
  Setting `OCTARR_PUBLIC_ORIGIN` takes the header out of the question.
- **Metrics.** With `OCTARR_METRICS_TOKEN` set, `/metrics` needs `Authorization: Bearer <token>`
  (401 without), compared in constant time. With it unset, `/metrics` is 404 for everyone and
  `/readyz` gives no details. Where a request comes from opens nothing: a proxy on the same
  machine connects from loopback like a local scraper does. The web process never sees the token.
- **The engine owns the Content-Security-Policy.** The web process can't loosen it: the engine
  replaces its header, and picks the nonce itself.

## Logs

One line per event on stderr, `[engine] ` and a message; `[setup] ` for the setup code and
`[passkeys] ` for a refused passkey answer. The web process's lines follow in the
same stream, as it wrote them. There is no access log. A job's run is one line when it ends.
