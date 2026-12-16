---
name: ask-octarr-first
description: Use before touching Sonarr, Radarr, a download client or a shell on the media host, whenever someone asks why an episode or movie is missing, whether a show is complete, or what is wrong with the pipeline. Answers come from octarr's read API with a `read` token; no app key, no SSH.
---

# Ask octarr first

octarr already reads every app in the pipeline and keeps its own record of what it found. Ask it
before you look anywhere else. Its answers name the cause, show the evidence and say what octarr
would do, and they never carry an app's key.

## What you need

- The octarr address, such as `https://octarr.example`.
- An API token with the `read` scope, made by the owner under Account → Tokens. Keep it in an
  environment variable, never in a file you print or a message you send:

```sh
export OCTARR_URL=https://octarr.example
export OCTARR_TOKEN=...   # given to you; never echo it
```

Every request below is a `GET` with the token as a bearer:

```sh
octarr() { curl -fsS -H "Authorization: Bearer $OCTARR_TOKEN" "$OCTARR_URL/api/v1/healer/$1"; }
```

## Rules

1. **Ask octarr before anything else.** Do not open an SSH session, a container shell or an app's
   own API to find out why something is missing. octarr has read it already.
2. **Never read or print an app's key.** Not from an env file, a compose file, a container's
   config or a process list. A `read` token is all this work needs. If an answer seems to need a
   key, stop and tell the owner instead.
3. **Report octarr's words.** Quote the cause id (`F-…`), the `why` sentence and the evidence. Do
   not guess a cause octarr did not name; an item with no cause is itself the finding.
4. **Do not act on a proposal yourself.** The `proposal` of an incident is what octarr would do,
   recorded for review. Changing an app by hand behind octarr's back is out of scope for this
   skill.
5. **Say how fresh the answer is.** Each route says it its own way. Mention it when it is more
   than a few minutes old:
   - `explain`: `lastFullAt`, when the last full pass finished.
   - `completeness`: `lastFullAt`, and `libraryStale` when an app's library could not be read and
     its rows are from an older read.
   - `incidents` and `incidents/{id}`: no `lastFullAt`. Each incident has `lastSeenAt`, when a
     pass last found it, and `resolvedAt` once it is over.

## Why is this episode or movie missing?

```sh
octarr "explain?q=Show%20Title&season=2&episode=5"   # one episode, by title
octarr "explain?series=12&season=2&episode=5"        # one episode, by the app's series id
octarr "explain?series=12&season=2"                  # every gap of a season
octarr "explain?type=movie&q=Movie%20Title"          # a movie
octarr "explain?key=episode:12:345"                  # an item key from another answer
```

Each item in `items` has:

- `state` and `stateSince`: where it stands (`wanted`, `no_release`, `stalled`, `import_blocked`,
  `unmonitored`, …) and since when.
- `overdue`, `deadlineAt` and `overdueByMs`: the clock. An item not due yet is not a problem.
- `cause`, `causeTitle` and `stage`: the named cause from the failure catalogue, such as `F-R7`
  for an aired season nobody monitors.
- `why`: the answer in plain words. Lead with it.
- `incident`, `evidence` and `proposal`: the incident it belongs to, the fields the diagnosis
  rests on, and what octarr would do (`class` `A0`–`A3` or `ESC`, `observeOnly: true`).

## Is this show complete?

```sh
octarr "completeness?q=Show%20Title"     # one show, every season, each gap with its cause
octarr "completeness?incomplete=1"        # every show that has a gap
octarr "completeness"                     # every show, counts only
```

Shows come by title, `limit` at a time (100 unless asked, at most 500). When `nextCursor` is not
`null`, ask again with `after=<nextCursor>` and the same filters for the next page. `matched`,
`totals` and `showsComplete` count every show that matches, on every page.

A show is `complete` when every aired episode of every season above 0 has a file, monitored or
not. Each season gives `episodes`, `aired`, `files`, `absent` (aired with no file), `missing`
(what the app lists as wanted), `notCovered` (aired, no file, season not monitored) and, for a
named show, `gaps` with the cause of each. Answer with the `verdict` and the per-season counts.

## What is wrong right now?

```sh
octarr "incidents"                               # every incident that is not resolved
octarr "incidents?stage=download_client"         # filter by stage, cause, app or status
octarr "incidents/42"                            # one incident, by the `id` a list gave
```

Incidents come the oldest first, a page at a time, the same way as the shows: `limit`, `after`,
`nextCursor`, and `matched` for how many match in all.

Name an incident by its `id`, never by its `key`: the key is text about the incident, scrubbed
like any other, and a scrubbed key names nothing. An item's `incident` carries the `id` too.

An incident groups items with one cause and one scope. Its detail has the `explanation`, the
`evidence`, the affected `items` (each one an `explain?key=` away) and the `proposal`.

## When octarr cannot answer

- `401`: the token is wrong, revoked or expired. Ask the owner for a new one.
- `404` with `service_off`: the healer is off; the answer says what it is missing.
- `503`: octarr's database did not answer. Try again in a minute; do not go around it.
- `400` with `bad_query`: the question was not one octarr takes; its `message` says why. A
  cursor from an old answer may name a show no longer in the library: start from the first page.
- An empty answer with an old `lastFullAt`: octarr has not read the library lately. Say so.
- `[redacted]` in a title or a message: it held something shaped like a credential, and octarr
  hid it. Quote it as it is.

In every case, report what octarr said and stop. The owner decides what happens next.
