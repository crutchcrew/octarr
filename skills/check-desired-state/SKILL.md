---
name: check-desired-state
description: Use to check that what was requested or wanted actually became playable, and to find requests stuck on the way.
---

# Check the desired state

What someone requested should end up in the library, playable. Use this skill to see how much of
what is wanted is there, and where each request stands.

## Connect

```sh
export OCTARR_URL=https://octarr.example.test
export OCTARR_TOKEN=oct_...      # read scope
octarr completeness              # how much of what is wanted is in the library
octarr timeline                  # each request, its stage, since when, and the next step
octarr timeline --json           # GET /api/v1/healer/timeline, for scripts
```

Both exit 5 when this octarr does not offer them yet.

## The stages

A request moves along these stages, in order:

1. **requested**: someone asked for it in the request manager.
2. **approved**: the request was approved.
3. **monitored**: the library app has it and watches for it.
4. **grabbed**: a release was sent to the download client.
5. **downloading**: the transfer is under way.
6. **imported**: the library app took the file.
7. **in_library**: the media server lists it.
8. **complete**: it is there and passed its checks; nothing is left to do.

A request can also end early: `declined` (the request was turned down) or `failed`.

## Find what is stuck

- Look for rows that have been on one stage for long (`SINCE`), and read the `NEXT STEP`.
- For one stuck title, use `octarr explain <item>` and `octarr incidents` (see the
  investigate-incident skill).
- A request still at `requested` or `approved` long after it was made often means the library app
  never picked it up; one at `grabbed` or `downloading` points at the download.

## Never

- Never read app API keys or octarr's config directory, and never ask the request manager, the
  library apps or the download clients directly. Every fix goes through octarr's decisions and
  actions.
