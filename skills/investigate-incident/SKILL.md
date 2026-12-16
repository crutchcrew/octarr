---
name: investigate-incident
description: Use when something in the library is missing, stuck or failing, to find octarr's incident for it, read why, and see what was done.
---

# Investigate an incident

The healer reads the apps on every pass, gives each tracked item a state, and opens an incident for
a cause it recognizes. Use this skill to read those incidents and what octarr did about them.

## Connect

```sh
export OCTARR_URL=https://octarr.example.test
export OCTARR_TOKEN=oct_...      # read scope
octarr status                    # services, apps, and the healer's last pass and counts
octarr incidents                 # every open incident
octarr explain <item>            # why one item is where it is, e.g. octarr explain tv:41
octarr actions --limit 50        # the ledger: what was proposed or done, newest first
```

Add `--json` to any of them for the API's own JSON (`/api/v1/healer/overview`,
`/api/v1/healer/explain?item=…`, `/api/v1/core/actions`). `explain` exits 5 when this octarr does
not offer explanations yet, or has no such item.

## Read an incident

Each incident shows its cause id and title, its state, its priority, how many items it covers,
since when, its scope, the evidence it rests on and what octarr proposes.

- **open**: seen, and nothing is under way about it yet.
- **acting**: a playbook is working on it; its rows are in `octarr actions`.
- **needs_decision**: the fix waits for the owner; it is in `octarr decisions` (see the
  review-decisions skill).
- **escalated**: nothing octarr may do itself; a person has to act.
- **resolved**: the cause no longer fires. Resolved incidents leave the list.

Priority `immediate` is told at once; `digest` waits for the daily digest.

In the ledger, a row's status says how far it got: `shadow` (recorded in observe mode, nothing
sent), `pending`, `executing`, `succeeded`, `failed`, `blocked` (a guard stopped it), `undone`, or
`needs_reverify` (a restart interrupted it; it is read back before anything else). `Mode` on top
is the kernel's mode; `SAFE MODE engaged` means nothing of class A1 to A3 is sent until an owner
clears it.

## Escalate to a person when

- The incident is `escalated`, or its cause is one octarr does not recognize.
- Safe mode is engaged.
- The same target keeps failing in the ledger.
- An app the incident depends on is unreachable in `octarr status`.

## Never

- Never read app API keys or octarr's config directory, and never call the apps directly to "check"
  or fix something. octarr's reads are the evidence; every write goes through its decisions and
  actions.
