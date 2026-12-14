# octarr

One place to rule your \*arr stack. Unify Jellyfin, Sonarr, Radarr, and friends.

```sh
bun install
bun run dev      # http://localhost:7575
```

The first visit opens `/setup`, which creates the admin account. It asks for a setup code: the
server prints one when it starts with no account, or set your own with `OCTARR_SETUP_TOKEN`.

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
