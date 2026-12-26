# Apple TV (the wall)

A read-only Apple TV "wall" shows, from across the room, whether anything needs
the operator. The TV is a narrow, read-only client: the primary (the daemon that
owns the device listener) enforces every TV rule and is the only control.

This page is the **TV wire contract** for the three primary jobs (TP1 pairing,
TP2 the wall route, TP3 profile control). TP1 implements T1-T4 and T8; TP2
implements T5-T6; TP3 implements T7. Change it only together with the app plans.
Goldens in `tests/fixtures/tv/` (written by the real Rust types, read back by
`tests/tv_wire_golden.rs`) win over prose.

Related: [device-kinds.md](device-kinds.md) (the kind table),
[device-watch.md](device-watch.md) (the HTTP surface the TV shares a listener
with), [device-tls.md](device-tls.md) (pinned TLS and the key fingerprint).

## The kind

`appletv` (label "Apple TV"). Tier is always `view`: raising it is refused from
every path (a rule pinned by a test), `may_hold_act = false`, `read_only = true`,
no approval cards. Its transport is `TvHttp`: its token is accepted only on
`/v1/tv/wall` and `/v1/tv/unpair`.

### Discovery

The primary advertises Bonjour `_nostromo._tcp` with a TXT record
`device_port=<port>`: the port of the device listener (`ws_addr`), which serves
the `/v1/tv/*` routes over TLS on that same port. It is a port number only and
carries nothing else. It is absent when the device listener is off or failed to
bind, and a satellite advertises nothing. Daemons older than this change lack
the key, so a TV falls back to 47101. The service's own SRV port is the local
IPC TCP port, not the device port. A LAN-visible port number is no new exposure:
the pairing routes are rate-limited and need the operator's approval.

## T1. Transport

HTTPS to the primary's device listener, same port as the phone's `wss://` and the
watch's HTTPS, pinned to the primary's key (`sha256/…`, see `device-tls.md`); one
request per connection, `Connection: close`; `POST` only; `Content-Type:
application/json`; `Authorization: Bearer <tv token>` on every route but the two
pairing routes; never an `Origin` header (`403 origin`). Plaintext under
`[devices] require_tls = true` → `426 {"error":"tls_required"}` (loopback exempt).
Errors as the watch surface: `400 malformed|invalid`, `401 unknown|revoked`,
`403 origin|not_a_tv`, `404`, `405`, `410 expired`, `411`, `413`, `415`, `429` with
`Retry-After`, `431`. Budgets: pairing routes 20 a minute per source IP; wall +
unpair 90 a minute per TV.

> Implementation note (TP1): the 20 a minute per source IP applies to
> `pair/start`. `pair/poll` is counted separately at 240 a minute per source IP,
> because the TV polls about once a second (T2) and up to three requests are open
> at once; 20 a minute would 429 an ordinary poll loop.

## T2. Pairing, started by the TV (no token)

- `POST /v1/tv/pair/start {"name":"<the TV's own name>"}` → `200 {"request_id",
  "code","poll_secret","expires_at_ms"}`. `name`: trimmed, control characters
  removed, at most 64 characters; empty → "Apple TV". `code`: six digits, from the
  pairing table's generator, single use, five minutes. `poll_secret`: 32 random
  bytes, base64url. At most **3** TV requests open at once (a fourth → `429` with
  `Retry-After` = seconds until the oldest expires). A request never appears
  anywhere but the primary's local admin clients (T3).
- `POST /v1/tv/pair/poll {"request_id","poll_secret"}` → `200 {"state":"pending"}`
  | `200 {"state":"approved","device_id","token","primary":{"name","port",
  "addresses"},"pin"?}` (delivered once; the request then closes) | `200
  {"state":"denied"}` | `410 {"error":"expired"}`. A wrong `poll_secret` or unknown
  id → `404`. The TV polls about once a second. A poll that fails without a verdict
  (unreachable, 5xx, 400, 403, 426) backs off: the next poll comes after 1 s, 2 s, 5 s, then 10 s
  for each further miss in a row, and a successful poll resets it. After **8** missed polls in a
  row the TV gives up and shows "Couldn't reach the server." with "Try again".
- **Pin.** The TV learns the pin on its first TLS contact (trust on first use) and
  shows the **fingerprint** (`device-tls.md`: first 64 bits of the pin's SHA-256,
  `4F2A 91C3 7B10 E5D2`) under the code. The approver compares it with the
  primary's (T3). `pin` in the approved answer is information only. After pairing
  the TV uses only that pin.

## T3. Approval, on the primary only

Local admin clients on the primary, never a device, never relayed by a satellite.

- `ClientMsg::DeviceTvRequests {request_id}` → `ServerMsg::DeviceTvRequestsResp
  {request_id, requests:[{pairing_id, name, expires_at_ms}]}`. The **code is never
  listed**: approving requires the code read off the TV.
- `ClientMsg::DeviceTvApprove {request_id, code}` → `ServerMsg::DeviceTvApproveResp
  {request_id, ok, device_id?, name?, error?: "not_found"|"expired"|"wrong_code"|
  "save_failed"}` (`save_failed`: the code was right but the new record could not be
  saved; nothing was approved and the request stays open).
  Five wrong codes against open TV requests close them all.
- `ClientMsg::DeviceTvDeny {request_id, code}` → same response shape; the TV's poll
  then answers `denied`.
- `ServerMsg::DeviceTvRequestsChanged {}`: sent to local admin clients (those
  following the `devices` topic) when a TV request opens, closes or expires (they
  re-ask with `DeviceTvRequests`).
- All four are `ServerClass::LocalOnly` / local-only client verbs: refused from a
  `Paired` peer and from a satellite uplink (any message carrying `origin`). This is
  how "a code cannot be approved from a satellite" holds. On a satellite's own
  daemon the verbs are answered `DeviceAdminError tv_on_primary`.
- CLI: `nostromo device approve <code> [--yes]` prints `Apple TV "<name>" is asking
  to pair. Its screen must show Server key <fingerprint>. Approve? [y/N]` then
  `Paired Apple TV "<name>" (View, read-only).`; with `--yes` the question is skipped
  but the fingerprint is still printed (`Server key …`), as it is the only defence on
  first contact; `nostromo device deny <code>`;
  `nostromo device list --pending` lists open TV requests (name, minutes left). On a
  satellite the commands say `Approve Apple TVs on the primary.` and exit 1.

An approval whose TV never collects its token (the request expires, or the answer
cannot be written to the TV) revokes the record it minted.

A TV code is redeemable by the approver alone: never by a WebSocket `PairCheck` or
`Pair`, `/v1/watch/pair` or a token rotation, and no other code approves as a TV.
Wrong codes against TV requests count only against TV requests, and the other way
round.

## T4. The kind

`appletv`; tier is always `view` (raising it is refused from every path, a rule
pinned by a test); label "Apple TV"; names unique like the watch ("Apple TV",
"Apple TV 2"), or the TV's own name when given. Its token is accepted only on
`/v1/tv/wall` and `/v1/tv/unpair`. On the WebSocket listener it is refused
(`Unauthorized not_paired`, close 4001); on `/v1/watch/*` → `403 not_a_watch`; on
`/v1/voice/*` → `403 not_a_phone`; other tokens on `/v1/tv/wall` or `/v1/tv/unpair`
→ `403 not_a_tv`. `/v1/tv/wall` is T5.

A TV record also carries a `tile_salt` (32 random bytes, base64url) that keys the
opaque tile ids of T5. An older daemon rewriting `devices.json` drops it, which
only re-keys the ids.

## T5. The wall (TP2)

`POST /v1/tv/wall {"after"?: "<rev>", "privacy"?: bool}` →
`200 {"v":1,"rev","as_of_ms","privacy","summary","hosts","mother"}`, or
`200 {"v":1,"rev","as_of_ms","unchanged":true}` when `after` equals the current
`rev`. Nothing else in the body is read: a TV's levels come from its own record
on the primary, never from the request. Fields:

- `rev`: the first 16 hex characters of SHA-256 over the serialised answer without
  `rev` and `as_of_ms`. Any change to what the answer says changes it; time alone
  does not.
- `summary`: `{"state":"red"|"amber"|"green","now":n,"waiting":n}` over hosts that
  are shown (not Hidden) and online. `now` counts focuses that are blocked or have a
  problem, plus Fred and Teri focuses in either state, counted anonymously (in the
  host's `blocked` and `problem` counts, never a tile or a name); `waiting` counts waiting focuses plus Mother jobs awaiting or failed. The
  primary never sends `grey`: grey is the TV's own judgement (no answer for 2
  minutes, or unreachable).
- `hosts[]`, in a fixed order (primary first, then satellites by name), Hidden
  hosts absent entirely: `{"host","level":"counts"|"names"|"details","primary":bool,
  "online":bool,"offline_since_ms"?,"dot":"red"|"amber"|"green"|"grey","counts":
  {"blocked","problem","waiting","working","idle"},"tiles"?:[…],"more"?:n}`. `tiles`
  present only when the host (or one of its focuses) is at Names or Details, at most
  50 per host ordered by section (now, waiting, working) then `since_ms`; `more` =
  the rest, omitted when 0. An offline satellite keeps its column: `online:false`,
  `offline_since_ms` (when it was last seen), `dot:"grey"`, zero counts, no tiles.
- tile: `{"id","section":"now"|"waiting"|"working","state":"blocked"|"problem"|
  "waiting"|"working","problem"?:"crashed"|"errored"|"held"|"no_reply"|"stopped","since_ms"?,
  "name","waiting_items":{"approvals","decisions","tracker"},"focus_level","label"?,
  "summary"?}`. `id` is opaque and stable for this TV: HMAC-SHA256 keyed with the
  TV's secret `tile_salt` over `host 0x00 tag`, the first 12 bytes, base64url; never
  the tag. `name` is `<Agent> in <Repo>` (or the agent alone), never the label. The
  repo follows push's work-owner and PHI rules for a repository name, but the owner
  is `FocusMeta.org`, the sidebar org (git remote or user-set), not push's remote
  owner: it must be known and not a work owner (Carefeed is always one;
  `push.work_owners` adds more), and the repo must not be in `phi_repos`. An unknown
  or work org, or a PHI repo, gives the agent alone, and then `label` and `summary`
  are withheld too (they can carry a ticket key, a doc title or the repo name). The
  wall relies on profile levels for host choice: a work laptop shows Counts unless
  the profile lists it. The voice summary's focus names follow the same rule.
  `label` and `summary` only when the tile's effective level is Details and the repo
  is shown, exactly as `disclosable_text` produced them. `since_ms` is absent for a focus: the view
  carries no time for a pending approval, a decision or a session problem. A stopped
  session is a problem (`"problem":"stopped"`), as it is red on the Mac. Idle focuses are counted,
  never tiled.
- `mother`: `{"running","awaiting","failed","jobs"?:[{"id","host","state":
  "running"|"awaiting"|"failed","name"?,"status_line"?}]}` over shown, online hosts.
  `failed` is a failure in the last 24 hours. A job follows its host's level (Counts:
  counted only; Names: `name`; Details: `status_line`); at most 20 rows, awaiting
  first. Never a failure reason, a cost, a pull request or a work-derived job. A job
  that is PHI (its repo, plan path, pull-request URL or queuing focus name matches
  `phi_repos`) or whose pull request's owner is a work owner (or does not parse) is
  counted only: no `name`, no `status_line`, no row. The voice summary follows the
  same rule.
- `privacy: true` in the request lowers every host (and every focus override) to at
  most Counts for that answer. The TV may only ask for less: any value of `privacy`
  that is not `false` or absent is read as `true`, except `null`, which is read as
  `false`.
- **Never in any TV answer:** transcript, pane content, activity stream, message or
  queue text, approval or decision content (a command, a question, its options),
  file or project paths, a tag, PR data, budget, a Fred or Teri focus, anything
  withheld from phones.

### How it is built, and why it polls

The primary collects the TV's own device view (the frames its paired session would
write, at the View tier, so everything withheld from phones is already withheld) and
builds the answer from an allowlist of frame types (`mother_jobs`,
`session_list_resp`, `focus_list_resp`, `focus_registry_updated`, `approval_pending`,
`decision_request`, `decision_resolved`, `tracker_summary`, `hosts`) and only the
fields above. There is no frame stream and no second per-TV filter: a frame type the
builder never reads cannot leak, which is how a modified TV app holding a valid token
still receives nothing beyond its profile.

The TV polls about once a second with `after`; an unchanged wall answers a few bytes.
A built answer is kept for 500 ms per TV, so a profile change reaches the TV within 2
seconds and a revocation answers `401 revoked` on the next poll.

## T6. Levels and defaults (TP2)

Levels `hidden < counts < names < details`. Host default: the primary → `names`; a
satellite named in `[devices.tv] names_hosts` (primary config, default empty) →
`names`; every other host, including one first seen after the TV paired → `counts`.
A work laptop's host therefore shows counts only (its red still turns the wall red,
with no words) unless the operator names it. A host the profile sets to Hidden is
removed before anything is counted, whatever its focuses say; otherwise a per-focus
override (TP3) raises or lowers one focus.

```toml
[devices.tv]
names_hosts = ["host-b"]
```

The summary rule is shared with the voice summary
(`src/ipc/glance.rs`). Per focus, in this order: **blocked** = a pending approval
(the Mac's red bar, slot 1); **problem** = the session crashed, was stopped, or a turn
failed (the same red bar, `last_problem`); **waiting** = an open decision on the focus, or a
tracker item marked needs-you (the Mac's amber bar, slot 2, reasons that reach a
device view); **working** = mid-turn; **idle** = the rest. A Mother job held, awaiting
or failed in the last day is waiting too. PR attention is excluded. A decision is
*waiting* on the wall (as on the Mac, where it is in neither bar); the Siri summary
keeps its own mapping of decisions (its D5). A second divergence, also on purpose: the
wall counts a stopped session as red (the Mac's red bar: "crashed or was stopped"),
while the voice summary does not count one as a problem (SP1's own rule, unchanged).
An offline satellite's last-known state never counts, and it does
not stop the wall going green (it greys its own column).

## T7. Profile control (TP3)

What an Apple TV shows is the operator's choice, made on the primary, never on the TV.
**The TV cannot raise its own level**: no `/v1/tv/*` route writes its profile, a TV's
paired connection is refused both verbs, and a satellite's uplink is refused them too.

Each host (the primary and every enrolled satellite) is shown at one level:
`hidden` (no column, nothing counted, none of its words), `counts` (numbers and a dot),
`names` (focus names as tiles) or `details` (also a label and a one-line summary). With
no override a host has its default (T6): the primary and the hosts in
`[devices.tv] names_hosts` show `names`, every other host `counts`. A **focus override**
(`host/tag`) raises or lowers one focus against its host, except under a Hidden host,
which stays hidden whatever its focuses say. A focus override need not name a focus
that exists now: it applies when the focus starts.

Local admin only: `ClientMsg::DeviceTvSetLevel {request_id, device, host, tag?,
level?}` (`level` absent with `tag` clears that focus override; `level` absent
without `tag` restores the host default) → `ServerMsg::DeviceTvProfileResp
{request_id, device, hosts:[{host, level, default:bool}], focuses:[{host, tag,
level}]}`; `ClientMsg::DeviceTvProfile {request_id, device}` → the same response.
`device` is an id or an exact name. Refusals are `DeviceAdminError`: `not_found` (no
such device, or revoked), `not_a_tv`, `invalid` (a host that is neither this primary
nor an enrolled satellite, or a malformed tag; clearing an override on a host that
is gone is allowed only while this TV still has a host or focus override for it), `not_saved`. A revoked TV's profile is left as it was. The profile
is kept in `devices.json`; a record without one reads as all defaults.

```
nostromo device tv-level <device> <host>[/<tag>] hidden|counts|names|details|default
nostromo device tv-profile <device>
```

`tv-profile` prints a row per host (`host-a  names (default)`) and then the focus
overrides. On a satellite both commands say `Set Apple TV levels on the primary.` and
exit 1. A change reaches the TV's next poll, within 2 seconds: the 500 ms cache of a
built wall is dropped when any profile changes.

## T8. Unpair and revocation

`POST /v1/tv/unpair {}` (bearer) → `200 {}`; the record moves to Revoked.
Revoking from the Mac or CLI works as for any device; the TV's next request
answers `401 revoked`.

## T9. What the TV draws (TA3)

The TV renders the answer it is given and never asks for more. The logic is `TvWallModel` (NostromoKit, `Tv/`),
pure over (last answer, receipt time, now); the views in `iOS/NostromoTV/Wall/` are thin over it.

- **Summary band:** one pill and one sentence from `summary` (`red` "2 need you now", `amber` "3 waiting on you",
  `green` "All clear"), plus "Updated 9:47" and a chip per offline satellite ("host-d offline since 8:10").
- **Staleness is the TV's own, from the receipt of the last answer** (an `unchanged` reply counts): under 30 s
  normal; from 30 s the "Updated" time turns amber-grey; from 2 min the pill reads "Not connected since 9:42" in
  grey and every dot, tile and the Mother line is grey (no red, amber, green or blue anywhere); the TV keeps
  polling and recovers with the next answer. Before the first answer: "Connecting to <primary>…" and no tiles.
  A `401` clears the wall first, then shows the no-longer-paired screen.
- **Columns** in answer order. A host with tiles shows sections (Needs you now, Waiting on you, Working); one without
  shows its counts in words ("1 blocked, 2 working"). Tiles are keyed by `id` and keep their place between polls; a
  tile that changes section goes to the end of the new one. What does not fit becomes "+N more" (the answer's `more`
  included). An offline satellite keeps a grey column and never counts or colours anything, whatever it sends.
- **Mother band:** "2 running · 1 awaiting · 1 failed", and the jobs the primary named. The wire carries no progress
  fraction, so none is drawn.
- **Burn-in and keep-awake:** the layout drifts by up to 8 pt, a step every 4 minutes; after 30 minutes of green the
  wall dims to "All clear · 9:47" and brightens on the next change; "Keep the TV awake" (default on) disables the idle
  timer only while the wall is in front. The only thing stored besides the credential is that setting.
- **Type and colour:** wall text at least 29 pt, the summary sentence at least 76 pt, every text pair at 3:1 or
  better (`TvWallMetrics`, `TvPalette`, pinned by `TvThemeContrastTests`).

## Threat note

LAN only. A stranger's TV that asks to pair gets a code nobody approves: a request
is listed to local admin clients on the primary alone, and approving needs the code
read off the TV's screen. The approver must **compare the Server key fingerprint**
the TV shows with the primary's (`nostromo tls show`): the TV takes the pin on its
first contact (trust on first use), so the comparison is what stops a machine in the
middle. A TV request opens only three at a time and lives five minutes; five wrong
codes close every open one. A paired TV can read the wall (TP2) and unpair itself,
and nothing else: every state-changing verb is refused for the kind.

Known limit: the three open slots are global (T2), so a stranger on the LAN can keep
them full with requests nobody approves until they expire (five minutes); the start
budget (20 a minute per address) is the only brake. Nothing of the stranger's gets
paired; the real TV is told `429` with `Retry-After`. The TV's token is recorded as
secured only when the poll that hands it over arrived over TLS.
