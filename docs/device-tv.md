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
  id → `404`. The TV polls about once a second.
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
  {request_id, ok, device_id?, name?, error?: "not_found"|"expired"|"wrong_code"}`.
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
  `Paired Apple TV "<name>" (View, read-only).`; `nostromo device deny <code>`;
  `nostromo device list --pending` lists open TV requests (name, minutes left). On a
  satellite the commands say `Approve Apple TVs on the primary.` and exit 1.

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
→ `403 not_a_tv`. Until the wall route lands (TP2), `/v1/tv/wall` answers `404`.

A TV record also carries a `tile_salt` (32 random bytes, base64url) that keys the
opaque tile ids of T5. An older daemon rewriting `devices.json` drops it, which
only re-keys the ids.

## T5. The wall (TP2)

`POST /v1/tv/wall {"after"?: "<rev>", "privacy"?: bool}` →
`200 {"v":1,"rev","as_of_ms","privacy","summary","hosts","mother"}`, or
`200 {"v":1,"rev","as_of_ms","unchanged":true}` when `after` equals the current
`rev`. Fields:

- `summary`: `{"state":"red"|"amber"|"green","now":n,"waiting":n}` over hosts that
  are shown (not Hidden) and online. The primary never sends `grey`: grey is the
  TV's own judgement (no answer for 2 minutes, or unreachable).
- `hosts[]`, in a fixed order (primary first, then satellites by name), Hidden
  hosts absent entirely: `{"host","level":"counts"|"names"|"details","primary":bool,
  "online":bool,"offline_since_ms"?,"dot":"red"|"amber"|"green"|"grey","counts":
  {"blocked","problem","waiting","working","idle"},"tiles"?:[…],"more"?:n}`. `tiles`
  present only at Names and Details, at most 50 per host, `more` = the rest.
- tile: `{"id","section":"now"|"waiting"|"working","state":"blocked"|"problem"|
  "waiting"|"working","problem"?:"crashed"|"stopped"|"errored"|"held"|"no_reply",
  "since_ms","last_activity_ms"?,"name","waiting_items":{"approvals","decisions",
  "jobs"},"focus_level","label"?,"summary"?}`. `id` is opaque and stable for this TV
  (derived with a per-TV secret salt; never the tag). `label` and `summary` only
  when the tile's effective level is Details, exactly as `disclosable_text`
  produced them. Idle focuses are counted, never tiled.
- `mother`: `{"running","awaiting","failed","jobs"?:[{"id","host","state":
  "running"|"awaiting"|"failed","name"?,"progress"?:{"done","total"},
  "status_line"?}]}`; a job follows its host's level (Counts: counted only; Names:
  `name`; Details: `status_line`). Never a failure reason, a cost or a work-derived
  job.
- `privacy: true` in the request lowers every host to at most Counts for that
  answer (the TV may only ask for less).
- **Never in any TV answer:** transcript, pane content, activity stream, message or
  queue text, approval or decision content, command text, file or project paths, a
  tag, PR data, budget, anything withheld from phones.

## T6. Levels and defaults (TP2)

Levels `hidden < counts < names < details`. Host default: the primary → `names`; a
satellite named in `[devices.tv] names_hosts` (primary config, default empty) →
`names`; every other host, including new ones → `counts`. A per-focus override can
raise or lower one focus (TP3). Summary classes: **now** = a pending approval on
the focus, or a session problem (`agent_problems`/`last_problem`), exactly the
Mac's red bar (`sidebar-badges.md`, slot 1); **waiting** = the Mac's amber reasons
that reach a device view (tracker needs-you, Mother hold / awaiting / attention
including failed jobs) **plus open decisions**; PR attention is excluded;
**working** = mid-turn; **idle** = the rest. An offline satellite's last-known state
never counts.

## T7. Profile control (TP3)

Local admin only: `ClientMsg::DeviceTvSetLevel {request_id, device, host, tag?,
level?}` (`level` absent with `tag` clears that focus override; `level` absent
without `tag` restores the host default) → `ServerMsg::DeviceTvProfileResp
{request_id, device, hosts:[{host, level, default:bool}], focuses:[{host, tag,
level}]}`; `ClientMsg::DeviceTvProfile {request_id, device}` → the same response. A
TV never sends these (local-only). CLI: `nostromo device tv-level <device>
<host>[/<tag>] hidden|counts|names|details|default`, `nostromo device tv-profile
<device>`. A change reaches the TV's next poll (within 2 s).

## T8. Unpair and revocation

`POST /v1/tv/unpair {}` (bearer) → `200 {}`; the record moves to Revoked.
Revoking from the Mac or CLI works as for any device; the TV's next request
answers `401 revoked`.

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
