# octarr

One place to rule your \*arr stack. Unify Jellyfin, Sonarr, Radarr, and friends.

```sh
bun install
bun run dev      # http://localhost:7575
```

`bun run dev` builds and starts the Rust engine in [`engine/`](engine/README.md), which runs
`astro dev` behind it: pages reload as you edit them, and every request passes the engine as it
does in a release. It needs a Rust toolchain; rustup installs the one `engine/rust-toolchain.toml`
pins. A change to the engine takes a restart.

The first visit opens `/setup`, which creates the admin account. It asks for a setup code: octarr
prints one when it starts with no account, on the line that begins with `[setup]`, or set your own
with `OCTARR_SETUP_TOKEN`.

## Run with Docker

The image is `ghcr.io/crutchcrew/octarr`, for amd64 and arm64. `nightly` is the newest build of
`main`. A release publishes its version, such as `0.1.0`, and moves `latest`.

Download [`compose.yaml`](compose.yaml), put the tag to run next to it in `.env`, and start it:

```sh
echo 'OCTARR_VERSION=nightly' > .env
docker compose up -d
docker compose logs octarr   # the line that begins with [setup] has the setup code
```

octarr is then at http://localhost:7575, and its database and the daily backups of it are in the
`octarr` volume, mounted at `/data`. The container runs as a non-root user on a read-only
filesystem, with no capabilities. The port is open to this machine only: set
`OCTARR_BIND_IP=0.0.0.0` in `.env` to open it to your network, and `OCTARR_PUBLIC_ORIGIN` when a
reverse proxy is in front.

The container runs the [engine](engine/README.md), which runs the app, restarts it when it dies or
hangs, and answers with a page that reloads itself in the meantime.

- **Health.** The container's health check is `octarr healthcheck`. From outside, `/healthz`
  answers 200 while the engine is up, and `/readyz` 200 once the app and the database answer too.
- **Stopping.** On a stop octarr finishes the requests in flight and closes its database, which
  can take up to 28 s. `compose.yaml` gives it 30 s. With `docker run`, pass `--stop-timeout 30`:
  Docker's own 10 s would kill it in the middle.
- **Metrics.** Set `OCTARR_METRICS_TOKEN` in `.env` to 32 characters or more, and `/metrics`
  answers a scraper that sends it as a bearer token. Without it `/metrics` answers 404.
- **Port.** The engine listens on 7575 inside the container, or on `OCTARR_PORT`. It doesn't read
  `PORT`.
- **Apps.** `compose.yaml` mounts `./config` read-only at `/config`, which is `OCTARR_CONFIG_DIR`
  in the image. The keys the files there name go in `.env` and in the `environment` of
  `compose.yaml`. This setup has not yet been tried in a container.

## Configuration

The engine is octarr's front door and the only part that keeps anything: it listens, holds the
database, signs people in and decides who may open what. The Astro host app in `apps/host`
(composing the bounded apps in `apps/downloads` and `apps/healer`) draws the pages as the engine's
web process, on a loopback port. It doesn't run on its own: started without the engine it says so
and exits.

The engine reads every setting, checks them all at start and reports every problem together
(`octarr config check` does only that):

| Variable                          | Default            | What it does                                                               |
| --------------------------------- | ------------------ | -------------------------------------------------------------------------- |
| `OCTARR_HOST`                     | `127.0.0.1`        | Address the server listens on                                              |
| `OCTARR_PORT`                     | `7575`             | Port the server listens on                                                 |
| `OCTARR_DATA_DIR`                 | `data`             | Folder for the database                                                    |
| `OCTARR_DATABASE_PATH`            | `data/octarr.db`   | Database file, when it should live outside the data folder                 |
| `OCTARR_PUBLIC_ORIGIN`            | from the request   | URL browsers use, such as `https://octarr.example`. Set it behind a proxy  |
| `OCTARR_TRUST_PROXY`              | none               | Addresses or networks of your proxies, comma-separated, such as `10.0.0.2` |
| `OCTARR_SETUP_TOKEN`              | random, logged     | Setup code for creating the first account                                  |
| `OCTARR_BACKUP_DIR`               | `data/backups`     | Folder for the daily backups of the database                               |
| `OCTARR_BACKUP_KEEP`              | `7`                | How many of those backups to keep                                          |
| `OCTARR_METRICS_TOKEN`            | none               | Bearer token for `/metrics` and the details of `/readyz`, 32 characters up |
| `OCTARR_WEB_PORT`                 | `7576`             | Loopback port of the web process. Must differ from `OCTARR_PORT`           |
| `OCTARR_WEB_DIR`                  | the app package    | Folder the web process runs in                                             |
| `OCTARR_WEB_COMMAND`              | `bun src/start.ts` | Command that starts the web process                                        |
| `OCTARR_WEB_STARTUP_TIMEOUT_MS`   | `60000`            | How long the web process has to answer for the first time after a start    |
| `OCTARR_WEB_LIVENESS_INTERVAL_MS` | `10000`            | How often the engine checks that the web process answers; `0` turns it off |
| `OCTARR_WEB_LIVENESS_TIMEOUT_MS`  | `5000`             | How long a check waits for an answer                                       |
| `OCTARR_WEB_LIVENESS_FAILURES`    | `3`                | Checks in a row without an answer before the web process is restarted      |
| `OCTARR_CONFIG_DIR`               | none               | Folder of `*.toml` files that declare the apps. See below                  |

Without a metrics token there are no metrics to read: `/metrics` answers 404.

## Apps

octarr reads the apps it works with from `OCTARR_CONFIG_DIR`, a folder of `*.toml` files, and
never writes to them. A file names the environment variable a key is in, never the key:

```toml
[[apps]]
kind = "sonarr"
name = "sonarr"
url = "http://sonarr.example:8989"
key_env = "SONARR_API_KEY"
```

octarr picks up a change within a few seconds, or at once on SIGHUP. A version with a problem is
turned down, the one that runs stays, and the Apps page lists what is wrong. Each service turns
on when the apps it needs are there: the healer needs a Sonarr or a Radarr, downloads a
qBittorrent or a Transmission. `octarr config check` prints what it found, with the keys masked.
The [engine's README](engine/README.md#apps-and-services) has the rules.
