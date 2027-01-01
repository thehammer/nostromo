# New sessions from devices

An accepted **Act** iPhone or iPad can **start a new session** on a personal Mac: it picks an agent, a project (or no
codebase), and optionally a model, an effort and a label, then signs one Create. This page is the contract: the rule,
the wire, the checks, what the Mac records, the limits and the install order.

In the apps, the switch is in the Mac's **Settings → Devices** and the form is behind **New session** on the iPhone's
and iPad's Sessions tab. The Mac shows who started such a session.

Code:
- `src/ipc/device_sessions.rs`: the switch, the choices and the checks on a device's choice.
- `src/ipc/act/session.rs`: the signed body and the start's plan.
- `src/ipc/act/{rules,primary,executor}.rs`: the signed verb.
- `src/ipc/uplink_sessions.rs`: the gate, the read, the start and the card on the satellite.
- `src/ipc/router/sessions_routing.rs`: the primary's routing of the read and its targeted reply.
- `src/mcp/tools/create_focus.rs`: `create_device_focus`.
- `src/ipc/session_manager/device_focuses.rs`: focuses the Mac app has not seen yet.

## The rule

- **Off by default, per Mac.** `[devices] sessions_from_devices = false` in `config.toml`. Absent, `false`, or any
  value that is not exactly `true` is off (a bad value warns). Only the operator app on that Mac changes it live. A
  change writes `config.toml` first and applies only if the write worked; it takes effect for the next action, with no
  restart. A hand edit applies on the next start. Each change is audited as `device_sessions_switched { enabled, by }`
  in the approvals audit.
- **iPhone and iPad with Act only.** Never a watch, an Apple TV, a View device or a satellite
  (`may_start_sessions` in [device-kinds.md](device-kinds.md)).
- **Personal satellites only.** Not a `work` Mac, and not the primary daemon's own host.
- **The Mac checks for itself.** The satellite verifies the signature against the key its human pinned, over its own
  host name. The primary checks first; the satellite never relies on that.
- **Built-in agents and protected repositories** (after that Mac's exemptions) are never offered and never accepted.
- **One Create makes at most one session.** A failure leaves no session, model record, registry entry or folder.

## The wire

Goldens are in `tests/fixtures/act/`.

### `device_sessions_get` / `set` / `state`: the switch (operator app only)

`device_sessions_set { request_id, enabled, operator_nonce }` and `device_sessions_get { request_id }` are answered by
`device_sessions_state { request_id?, enabled?, error? }`. The errors are `not_operator_app` (with `enabled` omitted)
and `save_failed`. A local peer sees the feature flag `device_sessions_v1`; a network peer never sees it.

### `device_sessions_card`: satellite → uplink → primary (retained per host) → iPhones and iPads

```json
{"type":"device_sessions_card","host":"mac-b","supported":true,"gate":"open" | "switched_off" | "not_personal"}
```

It names nothing: no agent, project, model or count. A `work` host's card is always
`supported: false, gate: "not_personal"`. It is published when the satellite connects, on every change of the switch and
every 5 minutes. **A host with no card needs updating:** an older daemon sends none.

### `new_session_options_get` / `new_session_options`: one device asks, that device is answered

```json
{"type":"new_session_options_get","host":"mac-b","request_id":"r1"}
{"type":"new_session_options","host":"mac-b","request_id":"r1",
 "gate":"open" | "switched_off" | "not_personal" | "not_accepted",
 "agents":[{"name":"cody","model":"sonnet","effort":"high"}],
 "default_agent":"cody",
 "models":[ /* this Mac's model catalogue */ ],
 "projects":["blog","notes-app"],
 "truncated":false}
```

The lists are empty unless the gate is `open`.

- **Agents:** the names of `~/.claude/agents/*.md`, sorted, less built-in agents (plugin-qualified names included).
  Each carries the model and effort the daemon would start it on. `default_agent` is `claudia` when present, else the
  first.
- **Models and efforts:** this Mac's catalogue.
- **Projects:** the direct, non-hidden folders of `code_root`, sorted, as the Mac's New Session dialog lists them.
  Folders without git are included. A worktree (`.git` is a file) is not. **Names only, never a path.**
- **Protected repositories** are left out twice over: by the folder's path (and where a symlink leads), and by the
  repository names in the remotes of `.git/config`, read without running git. A symlink into a subfolder is judged by
  every folder from its target up to `code_root`, so it cannot reach into a protected repository or a worktree.
  A plain folder that merely *contains* a protected clone (`code_root/acme/<repo>`) is not looked into and is offered.
- **Anything that cannot be decided is left out:** a symlink out of `code_root`, a name the plain-text filter would
  change, or a git config with an `include`, a `url` rewrite, or a line that needs more than git's plain form to read.
  Nothing says how many were left out.
- At most 200 agents and 500 projects; `truncated` says a list was cut.

The read is routed like a Perri review read. The device id comes from the connection, never the frame. Act, the
device's kind and this Mac's acceptance are checked before routing and again on the reply. It has 15 seconds, shares
the per-device read rate and the outstanding limits, and is class `ActText`: never broadcast, replayed, retained or
logged. A device that no longer may is told `not_accepted` and gets nothing else. A host that is not connected, is a
`work` host (the primary's own host is not a satellite, so it is "not connected") or is over a limit answers
`host_unavailable`. An older satellite drops the request unanswered.

### `device_act_session_create`: the signed verb

```json
{"type":"device_act_session_create","host":"mac-b","agent":"cody","project":"blog" | null,
 "model":"sonnet" | null,"effort":"high" | null,"label":"…" | null,
 "proof":{"action_id":"…","created_at_ms":…,"sig":"…"}}
```

`project: null` is **No codebase**. `model` and `effort` `null` mean "left alone". An unknown extra field makes the
action `malformed`.

Signed bytes are `proof::action_bytes` with kind `session_create` and the constant tag `new_session`. The body covers
**every** field, in the order agent, project, model, effort, label. Each is `-\n` when absent, else
`{byte_length}:{value}\n`, so absent and empty differ. `session-create-signed-bytes.json` holds a vector for each
combination. Freshness is **60 s** (10 s of clock skew ahead).

Success is `device_act_result` with state `session_started` and the new session's `tag`. The result can arrive before
the Mac's `focus_created`, and an attach sent then is refused as `stays_on_host`. So the apps open the chat only once
the Mac's focus list has the tag; after 15 s they say it was started and to look under Sessions.

## Checks, in order

**Primary:** Act → iPhone or iPad → the host is a connected personal satellite (its own name is `host_unreachable`, a
work host `egress_metadata`) → accepted by that host → shape, signature, freshness and the shared device rate limits.

**Satellite**, on its own record and clock, each with its own closed refusal:
1. Personal (`egress_metadata`).
2. Shape (`malformed`).
3. The device is accepted now (`not_accepted`, `revoked`) and is an iPhone or iPad (`kind_not_allowed`).
4. The signature over this satellite's host name, against the pinned key (`bad_proof`).
5. An action id seen before returns the recorded result, and never starts again.
6. Freshness.
7. The switch (`sessions_off`).
8. The session rate limit (`rate_limited`): **3 a minute and 20 an hour per device**.
9. The choices, against a list **built freshly** for this action (`choices_changed`). An unlisted agent, a path, `..`,
   a symlink out of `code_root`, or a project that has since become protected is refused. Nothing is substituted.
10. A durable `received` record, fsynced, before anything is made.

The switch and the acceptance are asked again just before the session is made (checking a model can take seconds).
The primary passes on a resend of a create it has already forwarded even when the signature has since gone stale, so
the phone is told what happened and not `expired`. Once the primary has forgotten the action (a restart, or a while
after its last word) a late resend is `expired`: ask with `device_act_status` before signing a new Create.

A refusal is final for its action id: to try again, the phone signs a new one. After a daemon restart, a `received`
action with no result is `lost` and is never re-run.

New refusal codes: `sessions_off`, `choices_changed`, `start_failed`. New result state: `session_started`.

## What is started

- The tag is `<agent>-<8 random hex>` (a `:` in the agent's name becomes `-`). It is never derived from the label. A
  live tag is never reused.
- A chosen model or effort is recorded as the focus's own, exactly as `nostromo.create_focus` records one. The cost
  ceiling that tool applies to **agents** does not apply to a person's signed choice. Left alone, nothing is recorded
  and the session starts on the daemon's default. An effort alone goes with the model the agent starts on. If the
  installed CLI cannot vouch for the catalogue, nothing is started (`start_failed`).
- The label has control and direction characters removed, is trimmed and cut at 60 characters. With none, the focus is
  named as the Mac would: "Cody in Blog" or "Cody (no codebase)".
- **No codebase** makes a new, empty, private folder under the spaces root (`create_space_folder`, the daemon's port of
  the app's `NoCodebaseFolder`), so no app needs to be running. The folder is reported as referenced while the focus is
  live, so the app's cleanup leaves it alone.
- Sensitivity is registered as for a local create. The phone may attach and send at once under the usual per-session
  rules.

## When the Mac app is not open

The app's registry push replaces the daemon's registry, so a focus the app has never seen would vanish. The daemon
holds each device-started focus until a push names it, keeps it over a restart (`device-focuses.json` beside
`config.toml`, mode 0600, at most 100), and announces it with `focus_created` to the operator app when it connects.
Once a push includes it, it is an ordinary focus: closing it on the Mac removes it.

Until that first push there is no other way to close it: open the Mac app.

The app reads `no_codebase`, `cwd` and `started_from` from `focus_created`, and its pushes send No codebase and the
folder back. The daemon also keeps its record for as long as the focus exists, puts `cwd`, `no_codebase` and
`started_from` back on every push, and uses the recorded folder for a start that names none.

**A limit:** after a daemon restart with the Mac app still closed, the focus is listed but its session is not running,
like every other focus on that Mac. The phone cannot attach or send until the app has connected.

## What the Mac records

- **Device activity:** one `received` line and one result line, kind `started_session`, with the device, the agent, the
  tag (once started) and the outcome. **Never** the label, project, path, model or effort.
- **Who started it:** `FocusMeta.started_from` is the device's display name. It goes to local peers only and is
  stripped for every network peer and the uplink, as `cwd` is.

## What leaves the Mac

| Data | Leaves? |
|---|---|
| Whether the host takes part, and the switch | In the card |
| Agent names, their start model and effort; model catalogue; project folder names | Only in `new_session_options`, to the one Act device that asked, with the gate open |
| Any path, repository URL, or how many projects were left out | Never |
| The new session's tag | In the result |
| `started_from` | Never (local peers only) |
| Anything about agents or projects on a `work` host | Never |

## Out of scope

Sessions on the primary, a first message in the Create, resuming, creating from a PR, anything for watch, TV or CarPlay,
and changing an existing session's model or effort.

## Install order

1. The daemon on the primary.
2. The daemon on each personal Mac.
3. The apps.

An older primary does not pass the new messages on, and an older satellite drops them (a Create then ends with no
answer, and the read with none). The card is what tells a new app which Macs need updating. Older apps ignore the new
frames. With the switch **off**, nothing can be started.
