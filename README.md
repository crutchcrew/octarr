# octarr

One place to rule your \*arr stack. Unify Jellyfin, Sonarr, Radarr, and friends.

```sh
bun install
bun run dev      # http://localhost:7575
```

The first visit opens `/setup`, which creates the admin account. It asks for a setup code: the
server prints one when it starts with no account, or set your own with `OCTARR_SETUP_TOKEN`.

## Run with Docker

The image is `ghcr.io/crutchcrew/octarr`, for amd64 and arm64. `nightly` is the newest build of
`main`. A release publishes its version, such as `0.1.0`, and moves `latest`.

Download [`compose.yaml`](compose.yaml), put the tag to run next to it in `.env`, and start it:

```sh
echo 'OCTARR_VERSION=nightly' > .env
docker compose up -d
docker compose logs octarr   # the line that begins with [setup] has the setup code
```

octarr is then at http://localhost:7575, and its database is in the `octarr` volume, mounted at
`/data`. The container runs as a non-root user on a read-only filesystem, with no capabilities.
The port is open to this machine only: set `OCTARR_BIND_IP=0.0.0.0` in `.env` to open it to your
network, and `OCTARR_PUBLIC_ORIGIN` when a reverse proxy is in front.

## Configuration

| Variable               | Default          | What it does                                                               |
| ---------------------- | ---------------- | -------------------------------------------------------------------------- |
| `OCTARR_HOST`          | `127.0.0.1`      | Address the server listens on                                              |
| `OCTARR_PORT`          | `7575`           | Port the server listens on                                                 |
| `OCTARR_DATA_DIR`      | `data`           | Folder for the database                                                    |
| `OCTARR_DATABASE_PATH` | `data/octarr.db` | Database file, when it should live outside the data folder                 |
| `OCTARR_PUBLIC_ORIGIN` | from the request | URL browsers use, such as `https://octarr.example`. Set it behind a proxy  |
| `OCTARR_TRUST_PROXY`   | none             | Addresses or networks of your proxies, comma-separated, such as `10.0.0.2` |
| `OCTARR_SETUP_TOKEN`   | random, logged   | Setup code for creating the first account                                  |
