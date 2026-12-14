# Changelog

All notable changes to octarr are documented here.
This file follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Accounts: the first visit creates the admin account with a setup code, and after that you sign in
  with a username and password, or with a passkey you added in your account settings.
- An event stream at `/api/v1/events` that tells signed-in pages what changed, so they can draw
  it again. An admin sees it at work on Account › Events. `OCTARR_EVENT_STREAMS_MAX` caps the
  streams open at once (256).
- API tokens for scripts: an admin makes one on Account › API tokens, with its scopes and an
  optional expiry, and sees it once. A token works only under `/api/v1/`, as
  `Authorization: Bearer <token>`, and can be revoked at once.
- A strict Content-Security-Policy on every page: scripts and styles only from octarr itself, or
  inline with a nonce made for that page, and no frames, plugins or other origins. Responses also
  carry `Cross-Origin-Opener-Policy`, `Cross-Origin-Resource-Policy` and a `Permissions-Policy`
  that leaves only passkeys on.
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
  - The volume holds one database, `octarr.db`, with the accounts in it, and its daily backups
    in `backups/`.
  - The port inside the container is 7575, or `OCTARR_PORT`. A `PORT` variable is not read.
