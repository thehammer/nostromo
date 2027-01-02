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

`200`, `profile: "voice"`, `badge`, `complete`, `jobs_current`, `reviews_current`, `not_in_badge`, `mother`, `activity`, `stale_hosts` and three groups, spoken in this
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

## V4a Unknown is not zero

Two flags say whether the counts behind an answer are known. Both are additive: a primary that predates them sends
neither, and an app reads an absent flag as `false`.

- `jobs_current` is `true` only when the primary's latest `mother list` succeeded and every job in it was read. It is
  `false` before the first success (the counts are then `0` because nothing is known), after a failure (the counts are
  from an earlier list) and when jobs could not be read.
- `reviews_current` is `true` only when every contributing host (the primary, and each satellite the push engine still
  remembers, connected or not) has fetched its review queue and its latest fetch worked. It is `false` with no push
  engine. A satellite reports a failed fetch as `queue_stale` on its `perri_state` frame.

`jobs_current` covers the primary's own list only. A satellite sends a list when its `mother list` succeeds and nothing
when it fails, so a connected satellite's job counts may be missing or old while `jobs_current` is `true`. A satellite
on an older Nostromo does not send `queue_stale`, so its queue counts as current once fetched.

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

## The iPhone's Siri commands

The app has three App Intents:

| Intent | Phrases |
| --- | --- |
| What needs me | "Does anything need me in Nostromo", "What needs me in Nostromo", "Nostromo status" |
| How are my jobs | "How are my jobs in Nostromo", "What jobs are running in Nostromo", "Nostromo jobs" |
| Reviews waiting on me | "Any PRs waiting on me in Nostromo", "Any reviews waiting on me in Nostromo", "Nostromo reviews" |

Each runs without opening the app and is allowed on a locked phone. It sends one request, pinned to the primary's key,
with the pairing's current token and the saved address; it opens no session socket and changes nothing. A launch of the
app on a locked phone, for this or anything else, starts no store and no session socket until the phone is unlocked or
the app is opened.

Each speaks counts only. Numbers are words up to ten, digits above. When `stale_hosts` is not empty, every count is
qualified, because a disconnected satellite may hold something the counts miss (the push engine forgets its items after
a while). The phone reads only how many entries there are, never a host name.

### What needs me

How many things need the operator (the sum of the three groups' `count`) and how many Mother jobs are running, for
example "Two things need you. Mother is running three jobs." With a Mac away:

- "Nothing needs you on the Macs that are connected. Mother isn't running any jobs on them. One Mac isn't connected."
- "Two things need you on the Macs that are connected. Mother is running three jobs on them. Two Macs aren't connected."

### Jobs

From `mother`: `running`, `queued`, `held.count` and `failed_today.count`. The request carries `day_start_ms`, the
phone's local midnight. `complete` and `badge` cover the needs-me groups, so this answer ignores them. Unless
`jobs_current` is `true` it says the Mac can't tell.

| Case | Spoken |
| --- | --- |
| Running and queued | Three jobs are running and two are queued. / One job is running and one is queued. |
| Nothing queued | Three jobs are running. |
| Nothing running | No jobs are running and two are queued. |
| Neither | No jobs are running or queued. |
| Held, added after | One needs you. / Two need you. |
| Failed today, added last | One failed today. / Two failed today. |
| A Mac is not connected | On the Macs that are connected, three jobs are running and two are queued. One Mac isn't connected. |

### Reviews

The `review` entries in `waiting.items`; of an item only `kind` is read. At most 12 items are sent across the three
groups, so the list is complete only when `waiting.items.count == waiting.count`. Unless `reviews_current` is `true`
it says the Mac can't tell, whatever was sent.

| Case | Spoken |
| --- | --- |
| List complete | No reviews are waiting on you. / One review is waiting on you. / Three reviews are waiting on you. |
| List cut, some reviews seen | At least three reviews are waiting on you. |
| List cut, none seen | I can't tell how many reviews are waiting. Open Nostromo to see. |
| Review notifications off, none seen | Review notifications are off on this iPhone, so I can't count reviews. Open Nostromo to see them. |
| The phone never heard the switch, list complete, none seen | Your Mac can't tell how many reviews are waiting right now. |
| A Mac is not connected | No reviews are waiting on you on the Macs that are connected. One Mac isn't connected. |

The primary leaves reviews out when this phone's Reviews notifications are off. The app stores that one switch, as the
primary last reported it in `push_status`, and forgets it when the phone is unpaired. Until it has one it does not
know the switch, so it speaks no zero.

### Failures

| Case | Spoken |
| --- | --- |
| What needs me: `complete: false`, `badge: null`, `jobs_current` or `reviews_current` not `true`, a missing or malformed field it needs | Your Mac can't tell what needs you right now. |
| Jobs: `jobs_current` not `true`, a missing or malformed field it needs | Your Mac can't tell you about your jobs right now. |
| Reviews: `complete: false`, `badge: null`, `reviews_current` not `true`, more items than `count`, a missing or malformed field it needs | Your Mac can't tell how many reviews are waiting right now. |
| No answer within 4 seconds | Nostromo can't reach your Macs. Check your VPN. |
| Not paired, no address, or `401` | This iPhone isn't paired with Nostromo. |
| A pairing with no server pin (nothing is sent) | Open Nostromo and secure this iPhone first. |
| `404` (an older primary) | Your Mac's Nostromo needs an update to answer by voice. |

### Limits of the counts

- What a disconnected satellite holds may not be counted; the answer only says how many Macs aren't connected.
- The needs-me and review counts come from this phone's notification list, so kinds switched off in settings are not
  counted, and neither are approvals on a phone with no push registration.
- A review count is not a total from the primary: with items left out of `waiting.items` it is a lower bound or unknown.
- The stored Reviews switch is only as fresh as the last `push_status` the app received.
