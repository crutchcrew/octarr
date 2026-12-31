# Changelog

All notable changes to octarr are documented here.
This file follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- Home is your library: every movie and show Sonarr and Radarr manage, in tabs for movies, TV shows
  and anime, each a poster with one sign for its status, from available and downloading to import
  blocked and missing. A card lifts under the pointer, or at a tap, and unfolds to say more: how
  far its downloads are, their speed and the time left, and what went wrong. Any status narrows the
  list, and the warning sign lists everything that needs a look. A show leads on to its seasons and
  episodes, each with its own status, download, file and problems. The same answers are under
  `/api/v1/healer/content` for a token with `read`.
- Accounts: the first visit creates the admin account with a setup code, and after that you sign in
  with a username and password, or with a passkey you added in your account settings.
- An event stream at `/api/v1/events` that tells signed-in pages what changed, so they can draw
  it again. An admin sees it at work on Account › Events. `OCTARR_EVENT_STREAMS_MAX` caps the
  streams open at once (256).
- API tokens for scripts: an admin makes one on Account › API tokens, with its scopes and an
  optional expiry and the agent it is for, and sees it once. A token works only under `/api/v1/`, as
  `Authorization: Bearer <token>`, and can be revoked at once.
- An action kernel: every change octarr makes to an app, from a service, a page or an API token,
  goes through one path that classes it, checks its guards and writes it to a ledger before it is
  sent. A fresh install only observes. The Ledger page lists every action with what came of it, and
  lets an admin choose observe, assist or auto, narrow a service or a playbook, undo an action, or
  engage safe mode, which freezes every change until an admin clears it, or take a standing rule
  away. An undo that destroys something is confirmed on the page. An app that is down or a
  storage sentinel that is gone holds back what could strike on missing evidence.
- A Decisions page for what octarr won't do without an owner: fixed choices, a deadline and a
  default that changes nothing, Always and Never rules, answers that destroy data taken only from
  an admin on the page and confirmed a second time, escalations that only tell, and one-tap links, kept for notifications,
  for answers that destroy nothing.
- Notifications on ntfy: set `OCTARR_NOTIFY_TOPIC` and add an ntfy app, and a new decision and its
  reminders reach your phone with a button to the page of each answer that destroys nothing, while
  the defaults and weekly reminders wait for a daily digest at `OCTARR_NOTIFY_DIGEST_HOUR` in
  `OCTARR_NOTIFY_TIMEZONE`. No message shows a credential of your apps.
- Healer answers "why is it missing?": an Incidents page with filters by state, cause, stage and
  app, a page per incident with its evidence, its items and what octarr would do about it, and a
  page that explains any show, season, episode or movie and reports each show's completeness,
  unmonitored seasons included. The same answers are under `/api/v1/healer/incidents`,
  `/api/v1/healer/explain` and `/api/v1/healer/completeness` for a token with `read`, and the
  `ask-octarr-first` skill tells an agent to ask there before it touches an app.
- Healer gives episodes and movies their covers in Jellyfin. A programme in the live TV guide
  without a picture gets the cover of its episode in the library, matched by show, season, episode
  and title, and an episode or movie without a cover has its images fetched again. The playbooks,
  `jellyfin-guide-covers` and `jellyfin-images`, only observe until an admin sets them to auto on
  the Ledger page.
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
- Your apps go in TOML files in a config directory, `OCTARR_CONFIG_DIR` (`/config` in the image).
  Each `[[apps]]` entry names the app's kind, a name, its address, and the environment variable
  its API key is in (`key_env`), or a user and the variable of the password (`password_env`). A
  key written into a file is refused. `octarr config check` checks the directory too and prints
  the apps with every secret masked. A link in the directory is followed only while it stays in
  it, as in the directories Kubernetes mounts.
- The app process gets ten of octarr's environment variables by name (`PATH`, `HOME`, `TZ`, the
  locale and the like) and nothing else. An app's key or password never reaches it, and a key
  cannot be kept in one of those variables.
- octarr reads the directory again when a file in it changes, and on SIGHUP. A version with a
  problem is turned down with every problem logged, and the running one stays.
- The healer and the downloads list are services. Each is on while the apps it needs are
  configured: the healer needs a Sonarr or a Radarr, the downloads list a qBittorrent or a
  Transmission. `services.disabled` in the config directory turns one off. While a service is
  off, its pages lead to the list of apps, which says what to add.
- `/metrics` has `octarr_app_up` and `octarr_app_contract_drift` for every app,
  `octarr_service_enabled` for every service, and `octarr_config_info` with the hash of the
  running app configuration.
- The navigation leads to Home, each service that is on, and Apps. Home has a card per service:
  what it says, why it is off, or that it couldn't answer, and how many of the apps answer. Apps
  lists each app with its kind, address, version, health and the services that need it, the
  running configuration's hash and when it was loaded, and the last version that was turned
  down, with its problems. Everything reads without JavaScript.
- `compose.yaml` mounts `./config` read-only at `/config`. Not yet tried in a container.

### Changed

- SIGHUP no longer stops octarr: it reloads the app configuration. Stop it with SIGTERM or SIGINT.
