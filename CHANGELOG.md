# Changelog

All notable changes to octarr are documented here.
This file follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Accounts: the first visit creates the admin account with a setup code, and after that you sign in
  with a username and password, or with a passkey you added in your account settings.
- A container image for amd64 and arm64, `ghcr.io/crutchcrew/octarr`, with a `compose.yaml` that
  runs it as a non-root user on a read-only filesystem with no capabilities. Everything it writes
  goes to the volume at `/data`.
- The image runs the engine, which runs the app, restarts it when it dies or hangs, and answers
  with a page that reloads itself in the meantime. For someone running the image:
  - The container's health check is `octarr healthcheck`. `/healthz` answers while the engine is
    up, and `/readyz` once the app and the database answer too.
  - A stop finishes the requests in flight and closes the database, which can take up to 28 s.
    `compose.yaml` sets `stop_grace_period: 30s`; with `docker run`, pass `--stop-timeout 30`.
  - `/metrics` serves Prometheus metrics to a scraper that sends `OCTARR_METRICS_TOKEN` as a
    bearer token, and answers 404 while the token is unset.
  - The volume holds the engine's database `octarr.db`, its daily backups in `backups/` and, for
    now, the accounts in `accounts.db`.
  - The port inside the container is 7575, or `OCTARR_PORT`. A `PORT` variable is not read.
