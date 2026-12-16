---
name: review-decisions
description: Use when octarr has decisions waiting for an answer, to read each one and approve or deny it through octarr.
---

# Review decisions

octarr prepares an action it may not take alone as a decision and waits for the owner. Use this
skill to work through that inbox.

## Connect

```sh
export OCTARR_URL=https://octarr.example.test   # where octarr is
export OCTARR_TOKEN=oct_...                      # an API token; read is enough to look
octarr decisions                                 # the open decisions, nearest deadline first
octarr decisions --json                          # the same, as GET /api/v1/core/decisions answers
```

`--url` and `--token` override the variables. Exit codes: 0 done, 2 usage, 3 cannot connect,
4 token refused, 5 not offered, 1 anything else.

## Read each decision

Every block shows the id, the class, the title, the deadline, the service and playbook, the target,
what it replaces and the choices, with the suggested one listed first and the default marked.

- **Class.** A0 reads only. A1 changes nothing that can't be changed back. A2 changes what an app
  keeps, within a budget. A3 needs the owner: that is why it is in the inbox. ESC is nothing octarr
  may fix itself: a person has to act, and approving changes nothing in the apps.
- **Replaces.** The files or transfers the prepared action would replace or remove, with their size,
  and whether that list was read back from the app. A list that was not read back is a guess.
- **Default.** What happens at the deadline if nobody answers. It always changes nothing.

For the full record of one decision: `GET /api/v1/core/decisions/<id>`.

## Answer

- An answer that destroys nothing: `POST /api/v1/core/decisions/<id>/answer` with
  `{"choice": "<choice id>"}`, using a token with the `approve` scope, or the one-tap link in the
  notification.
- An answer that deletes or replaces something, keeping a standing rule, or letting a playbook try
  again: only an admin signed in, on the Decisions page. A token can't, and a one-tap link is never
  offered for it.
- A token never answers a decision its own agent prepared.

## Never

- Never approve what deletes or replaces files without reading the preview, and never when the list
  says it was not read back from the app. Deny, or leave it to the default, and say why.
- Never read app API keys or octarr's config directory, and never call Sonarr, Radarr, a download
  client or any other app directly. Every write goes through octarr's decisions and actions.
