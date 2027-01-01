# Voice summary for Siri and Shortcuts

`POST /v1/voice/summary` answers a paired phone or iPad what needs the operator, in the **voice profile**: stricter than
the phone's screen, because Siri speaks the answer to whoever is in earshot. The primary enforces the profile. A
scripted client asking for it gets nothing outside it, even one holding Act: there is no body field that asks for more.

It is a read-only request on the device listener, the same surface as the watch's HTTP paths
([device-watch.md](device-watch.md)). Goldens: `tests/fixtures/voice/summary-response.json` (the response) and
`tests/fixtures/voice/view-parity.json` (an input view with its `push_waiting` frame and expected counts); they win
over this page.

## V1 Transport

HTTPS to the device listener, the same port as the phone's `wss://`, pinned to the primary's key. One request per
connection, `POST` only, `Content-Type: application/json`, `Authorization: Bearer <device token>` (never in the URL),
never an `Origin` header (`403`). Plaintext under `require_tls` is `426 {"error":"tls_required"}`. The parser and its
limits are the watch path's.

## V2 Route

Accepted only for a token whose device kind is `iphone` or `ipad`. A `watch`, `satellite`, `appletv` or unknown kind is
`403 {"error":"not_a_phone"}`. An unknown or missing token is `401 unknown`, a revoked one `401 revoked`. Its own budget
is 20 requests a minute per device (`429` with `Retry-After`). A summary that cannot be built within 5 seconds is
`503 {"error":"summary_unavailable"}`.

## V3 Request

`{"v":1,"day_start_ms":<int>}`. `day_start_ms` is the phone's local midnight in epoch milliseconds (the primary does not
know the phone's time zone); missing or negative means "now minus 24 hours"; a value in the future is capped at now. Unknown keys are ignored.

## V4 Response

`200`, `profile: "voice"`, `badge`, `complete`, `not_in_badge`, `mother`, `activity`, `stale_hosts` and three groups, spoken in this
order and coloured as the Mac colours them:

| Group | Colour | Holds |
| --- | --- | --- |
| `now` | red | approvals (one item per focus) and sessions with a problem (`crashed`, `problem`) |
| `waiting` | amber | Mother items (held or awaiting jobs, counted attention items) and reviews (a PR from someone else) |
| `decisions` | purple | open decisions, never in `now` |

An item is `{kind, reason, host?, work, agent?, name?, private?, approvals?, since_ms?}`. `kind` is one of `approval`,
`session_problem`, `mother_job`, `review`, `decision`; `reason` is a code, never text. `agent` is the asking agent's
class code (`mother`, `perri`, `claudia`, `other`), for a decision or approval on a personal host. `name` is spoken only
for a personal host, a focus label (or `<Agent> in <Repo>`) or a Mother job title, each redacted and at most 60
characters; a decision and a review never carry one. A **private** item (an item on a sensitive focus, whatever its
agent: the sensitive registry, Fred or Teri; a Mother job queued from a work item; a decision asked by Fred or Teri) has no host, no agent and no name, and is still counted. A work host's items never have a name or an
agent.

Items are ordered longest-waiting first in each group. At most 12 items are sent across the three groups together, in
spoken order (`now`, then `waiting`, then `decisions`); `count` is always the true count.

`mother` holds `running` and `queued` counts over every host the device sees, `held` (awaiting or needing the
operator) and `failed_today` (failed at or after `day_start_ms`). `activity` counts sessions working and Mother jobs
running. `stale_hosts` lists satellites in the device registry that are not connected, with `last_seen_ms`.

`complete` is `false` exactly when `badge` is `null` and `true` otherwise. When it is `false` the needs-me groups
(`now`, `waiting`, `decisions`) are **partial**: with no push engine the primary's own decisions and a satellite's are not
in the view. An app must not say "nothing needs you" then; it says the Mac can't tell right now.

## The badge identity

The approvals, Mother, review and decision items come from the device's own waiting list, computed exactly as
`push_waiting` is for that device (its capabilities, kind switches and schedule), read-only. `badge` is that list's
badge, the app icon's number; it is `null` when the primary runs no push engine (the groups are then built from the
device view, without reviews). With a push engine:

```
now.count + waiting.count + decisions.count == badge + not_in_badge.problems + not_in_badge.private
```

The two named differences: **sessions with a problem** (red on the Mac, never a notification item) and **private
approvals** (an approval on a sensitive focus is withheld from the device's list, so it is not on the badge, but is
counted as a private focus).

Two things the groups do not count today. A phone with no push registration has default capabilities (no approvals), so
it hears no approvals, consistent with its empty badge. A session that crashed on a sensitive focus (not Fred or Teri)
is not counted: the device's view drops that session, so there is nothing to count, and the omission leaks nothing.

## V5 No side effects

Answering marks nothing read, clears no notification and changes no push-engine state (the live map and the sent log
are the same before and after). It may update the device's `last_seen_at`, as any request does.

## V6 An older primary

Answers `404 {"error":"not_found"}`, the watch path's catch-all. The app reads it as "this Mac's Nostromo is too old to
answer by voice".

## What is never sent

An approval's command, path or tool input; a decision's question, detail, options or choice labels; a review's PR title,
repo or number; a Mother job's question, adherence notes or plan path; any session summary or message text; anything
from Teri or Fred; any focus label from a work host; a token, device id, request id, item reference, session tag or
address. The response has no free-text field other than `name` and `host`.

## The iPhone's Siri command

The app has one App Intent, "What needs me", with the phrases "Does anything need me in Nostromo", "What needs me in
Nostromo" and "Nostromo status". It runs without opening the app and is allowed on a locked phone. It sends one
request, pinned to the primary's key, with the pairing's current token and the saved address; it opens no session
socket and changes nothing. A launch of the app on a locked phone, for this or anything else, starts no store and no
session socket until the phone is unlocked or the app is opened.

It speaks counts only: how many things need the operator (the sum of the three groups' `count`) and how many Mother
jobs are running, for example "Two things need you. Mother is running three jobs."

When `stale_hosts` is not empty, every count is qualified, because a disconnected satellite may hold something the counts
miss (the push engine forgets its items after a while). The phone reads only how many entries there are, never a host
name:

- "Nothing needs you on the Macs that are connected. Mother isn't running any jobs on them. One Mac isn't connected."
- "Two things need you on the Macs that are connected. Mother is running three jobs on them. Two Macs aren't connected."

When it has no count it says why:

| Case | Spoken |
| --- | --- |
| `complete: false`, `badge: null`, a missing or malformed `stale_hosts`, or an answer it cannot use | Your Mac can't tell what needs you right now. |
| No answer within 4 seconds | Nostromo can't reach your Macs. Check your VPN. |
| Not paired, no address, or `401` | This iPhone isn't paired with Nostromo. |
| A pairing with no server pin (nothing is sent) | Open Nostromo and secure this iPhone first. |
| `404` (an older primary) | Your Mac's Nostromo needs an update to answer by voice. |

Limits of the counts:

- What a disconnected satellite holds may not be counted; the answer only says how many Macs aren't connected.
- The counts come from this phone's notification list, so kinds switched off in settings are not counted, and neither are
  approvals on a phone with no push registration.
