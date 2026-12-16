---
name: manage-space-and-merges
description: Use when disk space runs low or a series exists twice, to find what octarr says can be deleted or merged and approve it through decisions.
---

# Manage space and merges

octarr lists the torrents that can be deleted to free space, each with a reason, and prepares
merges of a series that exists twice. Neither happens until the owner approves it.

## Connect

```sh
export OCTARR_URL=https://octarr.example.test
export OCTARR_TOKEN=oct_...      # read scope
octarr space                     # what is reclaimable, and each candidate with its reason
octarr space --json              # GET /api/v1/healer/space, for scripts
octarr decisions                 # the deletions and merges waiting for an answer
```

`space` exits 5 when this octarr does not offer the space report yet.

## Read the reclaimable list

Every candidate names its client, its size, its reason and, once one is prepared, its decision.
The reasons:

- **orphan**: no library item points at it any more.
- **superseded**: every episode it holds is in the library from other files. When those came
  from a season pack, the pack is named.

Two kinds are counted apart and never offered for deletion: torrents held back (finished too
recently, holding a file whose episode can't be told, or the last copy of an episode), and copies
(the library holds a copy of the files instead of a hardlink, so the space is used twice).

Deleting a candidate is a decision: approve it in the decision inbox (see the review-decisions
skill). A deletion removes files, so it is answered only by an admin signed in, on the Decisions
page, after reading what it removes.

## Merges

When a series was folded into another upstream, the merge assistant (`/healer/merges`) prepares a
migration: it imports the removed series' files into the one that stays, then removes the old
entry from the library app without deleting files. It waits for approval like any other
decision. Read which series survives and which files move before approving.

## Never

- Never approve a deletion or a merge without reading its preview, and never one whose list was not
  read back from the app.
- Never delete from a download client or a library app yourself, never read app API keys or
  octarr's config directory, and never call the apps directly. Every write goes through octarr's
  decisions and actions.
