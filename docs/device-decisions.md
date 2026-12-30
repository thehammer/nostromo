# Decisions from devices

An accepted **Act** iPhone or iPad can answer a decision a session on a personal Mac is asking
(`nostromo.ask_decision`) with **one of its choices, or Dismiss**, signed on the device and proved with Face ID.
This page is the contract: the rule, the wire, the gate order, the card digest, the `stays_on_host` table, the
refusals, how a decision ends and the threats. It is the decision-shaped twin of [device-approvals.md](device-approvals.md);
read that first for the parts the two share (the signed-action envelope, refusal finality, the activity log).

This is the **host side** (the Mac running the session) and the **primary's side** (routing, and answering for its
own sessions: see "On the primary" below). The primary forwards a decide to a personal satellite through the generic act
path and with its own checks (the Act key, accepted, shape, signature, the 60 s window and the allowance); a refused
decide is final there, like a refused approve. The Mac app's switch shipped with the Mac app; the push facts shipped with P1, and the phone's card (A1) reads the new fields.

## The rule

* **Which decisions.** Only on a focus the device can already reach: personal egress, accepted on that Mac under its
  current key, not **sensitive** (`SensitiveTags::tag_is_sensitive`) and not **protected on that Mac** after
  `phi_repos_exempt` (`PhiScope::tag_is_shareable`). On top of that the Mac's **"Decisions from devices"** switch must be
  on: `[devices] decisions_from_devices = true` in `config.toml`, **off by default**. Only a human at that Mac turns it
  on: the Mac app's click (the operator nonce) or a hand edit (which applies on the next start, like every config key).
* **Answers.** One of the choices the request offered, or Dismiss. An answer that is neither decodes `unknown` and is
  refused `malformed` before the signature is looked at. A choice the request did not offer is `malformed` and the
  request stays open.
* **Binding.** The signature covers the request id, a digest of the exact card the device drew, and the answer. A
  changed, replaced or re-raised decision cannot be answered with an old signature. An answer not delivered within
  **60 s** of signing expires.
* **First answer wins** between the Mac, any number of devices and the timeout. The loser is told who answered.
* **Audit with closed facts.** No prompt, detail, label or choice id in Device activity, in the approvals audit or in any
  log line. Decode errors are logged by class only.

## The wire

Every new enum has `#[serde(other)] Unknown`. Fixtures are `tests/fixtures/act/` (built by `tests/act_decide_golden.rs`
from the real serialiser).

* **Answer:** `device_act_decide { host, tag, request_id, card_digest, answer, proof }`, signed with kind `"decide"` over
  the usual canonical bytes; the body hash is over `"{request_id}\n{card_digest}\n{answer}"` where `answer` is
  `choice:{choice_id}` or `dismiss`. `answer` on the wire is `{"kind":"choice","choice_id":"…"}` or `{"kind":"dismiss"}`.
  The result is the existing `device_act_result`: `answered` (`by` the device, `choice` its choice id), `answered_elsewhere`
  (`by` is the Mac's host name or the other device's name; `choice` is what they chose, absent for Dismiss) or `refused`
  with a closed `reason`.
* **Request frame:** `decision_request` gains, each omitted when false or none (so an older Mac or phone sees
  byte-identical frames): `devices_may_answer`, `stays_on_host` and `you_may_answer`.
  `devices_may_answer` and `you_may_answer` are **host and primary facts and never reach a peer** from the host, at any
  trust (`without_push_facts`; the personal satellite's uplink copy is stamped with `devices_may_answer` after shaping, as
  `approval_pending` is). `you_may_answer` is declared here and stamped by the primary only. `stays_on_host` reaches
  peers. A work host's metadata copy carries exactly these two closed facts too (see "Work hosts").
* **Resolved frame:** `decision_resolved` gains `by_device` (the device's name), omitted when the Mac answered, the request
  timed out or it was cancelled. A personal host's uplink copy keeps it; a work host's drops it (the device's name
  travels only in the act reply's `by`, redacted again by the primary).
* **Switch (operator app only):** `device_decisions_set { request_id, enabled, operator_nonce }`,
  `device_decisions_get { request_id }`, answered and broadcast to the operator app's connections as
  `device_decisions_state { request_id, enabled?, error }` (`not_operator_app`, `save_failed`); `enabled` is **omitted** on a
  `not_operator_app` refusal. Feature flag `device_decisions_v1`, advertised to local peers only. The switch is written to
  the file **first**; a failed save applies nothing. A change is audited as `device_decisions_switched { enabled, by:
  operator_app | config }` in the approvals audit, and every open decision is stamped again and re-broadcast.
* **Device activity:** kind `answered_decision`, with a result and a reason, nothing else. A refused decide is recorded
  under that kind too, which is how a restart knows it is final.

## Gate order

One function, `decision_gate` in `src/ipc/uplink.rs`, used for the facts and by the executor:

1. this satellite is personal and the switch is on, else `decisions_off`;
2. the device is accepted here now under its current key, else `not_accepted` (skipped for the facts stamp);
3. the tag is not sensitive (nor driven by a network peer, as for approval cards), else `focus_closed`;
4. the tag is shareable after `phi_repos_exempt`, else `focus_closed`.

`devices_may_answer` is steps 1, 3 and 4 holding **and** `stays_on_host` being none. The single rule
`device_may_answer_decision(facts, holds_act_now, accepted_by_host, kind)` in `src/ipc/act/decide.rs` is false for a watch
(and for any kind that is not an iPhone or iPad), and is the one function the host, the primary and the push engine call.

## Checks on an answer, in order

Satellite (`act/executor.rs`), on its own clock and record: personal; shape (`malformed`: `request_id` a UUID,
`card_digest` 43 base64url characters, a choice id of 1 to 200 bytes with no control character, a known answer);
a **watch** device (`not_answerable`); standing (`not_accepted`, `revoked`); the signature over **this satellite's own host
name** (`bad_proof`); an action id already seen answers its recorded state; freshness at 60 s (`expired`, 10 s ahead is
`clock_skew`); the hourly allowance (`rate_limited`: a decide spends the hourly allowance, not the 2 s message bucket);
the decision gate; a durable `received` record; then `DecisionRegistry::answer_from_device`, which decides the rest
atomically under the registry's lock, from the stored request itself:

1. no open request with that id: the endings ring says `answered_elsewhere` (with who), `timed_out`, or `not_pending`;
2. open, but for another focus than the one signed: `focus_closed`;
3. the digest of the **stored** request differs from the signed one: `request_changed`;
4. the content keeps it on the Mac (`stays_on_host`): `not_answerable`;
5. a choice id that was not offered: `malformed`, and the request stays open;
6. the signature is dated more than 10 s before the request was shown: `clock_skew`;
7. otherwise the registry resolves it through the same path as the Mac's own answer (so a queued request is promoted and
   broadcast as usual), with `by_device` set.

**A refusal is final**, exactly as for approvals: every refusal after the signature is known to be the accepted device's
is recorded under that (device id, action id) and a repeat of the same frame is told that refusal and never decided,
after the gate opens again or the acceptance is restored. The record is kept 10 minutes (`ACT_DEDUPE_TTL`) while a proof
is valid 60 s, and is reloaded from the activity log after a restart. A watch's refusal and a frame whose signature does
not verify for a device this Mac knows are told but not remembered.

## The card digest

`card_digest` is the base64url (no padding) of SHA-256 of these UTF-8 bytes, where `byte_len` is the length in bytes:

```
nostromo-decision-card/1\n
{request_id}\n
{deadline_ms or empty}\n
{byte_len(prompt)}:{prompt}\n
{byte_len(detail)}:{detail}\n          (detail "" and 0 when absent)
{choice_count}\n
then, for each choice in offered order:
{byte_len(id)}:{id}\t{byte_len(label)}:{label}\t{byte_len(detail)}:{detail}\n
```

`deadline_ms` is the deadline **as it is on the wire**, in milliseconds since the epoch, exact to the millisecond: the host
cuts the deadline to whole milliseconds when it builds the request, so the frame carries exactly `.mmmZ` and the digest
hashes that same value. A phone that parses the string reads the same number **only if it reads the digits or rounds**: it must take the
whole seconds and the three fractional digits with integer arithmetic (the Kit does), or ROUND a floating-point value, never truncate it.
`Int(date.timeIntervalSince1970 * 1000)` truncates and is 1 ms off for a few percent of deadlines, and every such decision would answer
`request_changed`. `decision-card-digest-subsecond-deadline.json` carries the string (`deadline`) beside its `deadline_ms`, with a value
truncation gets wrong; the Rust test and the Kit test both read it. The device hashes what it drew and never echoes a digest
the daemon sent. The vectors are `tests/fixtures/act/decision-card-digest-*.json`; both the Mac and Kit decode them.

## `stays_on_host`

A decision whose card cannot be drawn whole and checked on a phone stays on the Mac, whatever the switch says. Precedence:

| Value | When |
|---|---|
| `too_many_choices` | more than 4 choices |
| `hidden_characters` | a hidden character (the approvals rule, `is_hidden_char`: control characters other than newline and tab, direction controls, zero-width and format characters, unusual spaces) in the prompt, the detail, a label or a choice detail |
| `too_long` | more than 4,000 Unicode scalars (newlines not counted) or 80 lines, over the prompt, detail, every label and every choice detail together |

An unknown value from a newer daemon decodes `unknown` and is treated as staying on the host.

## Refusals

| Reason | Cause |
|---|---|
| `decisions_off` | the Mac's switch is off |
| `not_accepted` / `revoked` | the device is not (or no longer) accepted on this Mac |
| `focus_closed` | the focus is sensitive or protected, or the request belongs to another focus |
| `not_answerable` | a watch, or the content keeps it on the Mac |
| `request_changed` | the digest does not match the open request |
| `timed_out` | the request ended by its own timeout |
| `not_pending` | no such request is open or recently ended (also a cancelled one) |
| `malformed` | shape, an unknown answer, or a choice that was not offered |
| `bad_proof`, `expired`, `clock_skew`, `rate_limited` | as for every signed action |

In every case the decision is unchanged and still open, unless the reason says it had already ended.

## How a decision ends

The registry keeps an **endings ring**: request id to (how it ended, the device name or "this Mac", when). It is kept 10
minutes and capped at 256 entries. The Mac's own answer, a timeout, a withdrawal and a cancelled session record into it
too. A late device is told:

* the Mac or another device answered first: `answered_elsewhere`, naming the winner (and the choice, absent for Dismiss);
* the request timed out: `timed_out`;
* anything else, including a request that was raised again under a new id: `not_pending`.

A device answer then the Mac's own gets the existing "already answered" from the Mac; the broadcast `decision_resolved`
names the device.

## Threats

* **A signature replayed for another decision.** The request id and the digest are in the signed body; a new request has a
  new id.
* **A signature for an open focus used on a sensitive one.** The registry checks the request's own tag against the signed
  tag before anything else.
* **A card the phone drew differently from what the Mac holds.** The digest is of the stored request, computed on the Mac;
  any difference is `request_changed`. A decision with text a person cannot see for what it is never leaves the Mac.
* **A free-text channel.** The only things a device can supply are a choice id the request offered, or Dismiss.
* **A phone with a slow clock.** A signature dated more than 10 s before the request was shown is `clock_skew`.
* **Leakage.** No log, activity or audit line holds a prompt, detail, label or choice id.

## On the primary

A session on the **primary itself** raises decisions like any other. The primary is a host for this one verb, and
only this one.

* **Accepted means "holds Act now".** The primary has no acceptance store of its own: a device is accepted on the primary
  when it holds Act now, that is its pinned key and the Act tier the primary's human raised. Revoking or lowering the
  tier ends it at once.
* **Where it runs.** `device_act_decide` whose `host` is the primary's own name (`Welcome.host`, sent to network peers by
  a primary that lists `act_decide_v1`; the feature is also listed to a local peer, which is told no name) runs on the primary through the **same executor** a satellite runs, over a target
  whose standing is "holds Act now". The checks, their order and the refusal words are therefore the satellite's, as
  listed in "Checks on an answer" (a decide the executor refuses is final and written to the primary's Device activity as
  `answered_decision`, with the device's name and ids only). The gate is the primary's own: its "Decisions from devices"
  switch, its sensitive tags and its `phi_repos` after `phi_repos_exempt` (`[push]`; the built-in list without a `[push]`
  table). The allowance is the primary executor's own, counted apart from each satellite's.
* **Reading the state.** A `device_act_status` whose `host` is the primary's own name is answered by the same executor,
  from its record of the decides it ran (counted and limited as a satellite's are): the state only, as any status read
  gives it.
* **A satellite cannot take the primary's name.** A satellite whose record is named like the primary is refused at
  admission (`unauthorized`, reason `host_name_is_the_primarys`, close 4001) and never entered in the host table: a
  signed decide for that name would otherwise be the primary's. Re-pair it under another name.
* **What stays refused.** Send, stop, answer and approve for the primary's own sessions are still refused
  `host_unreachable`: the primary has no host record for itself, and nothing else was agreed. A decide for a **personal
  satellite** is forwarded as before, and so is one for a **work** host (see "Work hosts"); every other act kind for a
  work host is still `egress_metadata`.
* **`you_may_answer`.** In each connection's write step the primary stamps `you_may_answer` on a `decision_request`,
  for a `Paired` peer only: `device_may_answer_decision(facts, holds_act_now, accepted_by_host, kind)` with the facts on
  the frame, the device's kind, and the host's acceptance (for a session on the primary: holding Act; for a personal
  satellite's: that host's last acceptance report). `devices_may_answer` is then cleared. Every other trust (the Mac
  app, another local process, TCP and routed peers) is sent neither fact.
* **Staleness.** The stamp is made when the frame is written, and acceptance can change while the request is open
  (the tier lowered, the host's report replaced, the switch turned off). A stale `true` only ever produces a refusal with
  its reason when the device answers, never an action: every gate is judged again on the answer.
* **From a personal satellite.** A satellite's `decision_request` is admitted with `devices_may_answer` only when
  consistent: never with `stays_on_host`, never from a work host, and never with `you_may_answer` (the primary's alone).
  An inconsistent frame is refused whole, as the approval facts are. A satellite's `decision_resolved.by_device` is
  redacted again by the primary (control and format characters stripped; dropped when empty or over 64 characters).
  A work host's inconsistent frame (`stays_on_host` with `devices_may_answer`, or any `you_may_answer`) is refused whole too.

## Push

The push engine reads the same facts off the primary's broadcast (`devices_may_answer`, `stays_on_host`, and `by_device`
on the resolution) and applies `device_may_answer_decision` per device, so `push_waiting` tells each phone which
decisions it `may_answer` and which need the Mac, keeps that list live while connected, and `push_detail` says how a
decision ended (answered on a host or from a device, dismissed, timed out, cancelled) for ten minutes. What a
notification says is unchanged. See [push.md](push.md#what-the-app-is-told).

## Install order and mixed versions

Install the Mac (satellite) first. An older Mac does not know `device_act_decide`: it refuses it, and the phone is told
nothing is answerable. A newer Mac with an older phone or app is unchanged: every new field is omitted unless set, and
the switch is off. The Mac app's switch and the phone's card have shipped; the card answers only against a primary that lists `act_decide_v1`.

## Work hosts

A **work** satellite (`[uplink] egress = "work"`) publishes metadata only. Decisions are the one thing a device may
answer there, and the first content that leaves such a Mac. A device may also turn Perri's auto mode off there. This
section is its whole contract.

**Who may answer.** The same rule as everywhere: the Mac's "Decisions from devices" switch is on, the focus is not
sensitive and not protected on that Mac (after `phi_repos_exempt`), the content does not stay on the Mac, and the device
is accepted on that Mac. A work satellite therefore **takes acceptances** (it loads its acceptance store, is sent the
roster and reports acceptances like a personal one; the Devices pane shows them unchanged) and nothing else changes for it.

**What a work host executes.** `device_act_decide`, and the unsigned `device_perri_auto_off`, which can only turn
Perri's auto mode off ([perri-auto-mode.md](perri-auto-mode.md)). Nothing else. Every other act kind (send, stop, answer,
approve, a status read, turning auto mode on or keeping it on) is still refused by the primary (`egress_metadata`) and,
if one arrives anyway, dropped by the satellite and counted (`work_drops`). A work host's `act_reply` is taken only as the
`device_act_result` of an outstanding **decide** or **auto-mode off** for that host (`by` redacted again), or as a
decision card (below); anything else is dropped.

**The tag.** The device sees, and signs, the **pseudonymous** tag the host publishes (`f-` and eight hex). The
satellite maps it back by computing `pseudonymous_tag(host_key, t)` over its live focus tags; no match is `focus_closed`.

**What leaves, to whom.**

* The metadata shell (`decision_request`, no text, choices `c0..cN`) gains exactly two closed facts: `devices_may_answer`
  and `stays_on_host`, stamped after the shaping. The push engine reads them as for a personal host. The primary stamps
  `you_may_answer` per connection, and for a work host it is true only if that device's connection was written the card.
* The text leaves only as `device_decision_card { host, tag, request_id, prompt, detail, choices, deadline, agent_class,
  stays_on_host }`, on the uplink's `act_reply` frame, only while the gate allows (switch on, tag not sensitive,
  shareable after exemptions, content not staying on the Mac), **a device is accepted on that Mac** (with nobody to
  give it to, the text does not cross), and only for a decision whose shell was published. It is sent before its shell.
  The work host judges its open decisions again, on the real tag as the daemon broadcast them, when the switch, an
  acceptance or its registry changes and when the uplink reconnects (it retains an open decision until it resolves or
  its deadline passes), so a decision opened before a device was accepted becomes answerable, and one that turned
  protected is told to the primary as closed.
* Perri's auto-mode status card, `perri_auto_status`: closed words, times floored to the minute and one capped count. No
  repository, PR, text, login, review id, head, device or person name
  ([perri-auto-mode.md](perri-auto-mode.md#the-status-card)). It is rebuilt by `redact_for_uplink_metadata` and refused by
  the primary in any other shape.
* `ServerClass::ActCard`, with `may_receive` false for every trust: no broadcast, subscription, replay, snapshot, push
  engine or uplink metadata path carries it.

**On the phone** a decision's prompt, detail and choice labels are held in memory only: the phone's content cache never writes a `decision_request` or `decision_resolved` frame (by message type, whichever host sent it) and drops any it finds on launch.

**Where it is held.** The primary keeps the latest card per (host, request id) **in memory only**, at most 64 per host.
It is dropped when the decision resolves (`decision_resolved` from that host), when the host stamps the request again
with `devices_may_answer` false (the switch went off, or the repository became protected), **when the host's published
registry stops listing the card's session** (it was marked sensitive: its shell is never published, so the registry is
the primary's only word), when the host reports that no device is accepted, at its deadline, when the host's uplink
ends or is replaced, and past the cap oldest first. The registry check is the primary's own and does not depend on any
withdraw frame arriving: a card is written, and a shell's `you_may_answer` judged, only while the registry lists its
session (a card that arrives first waits for the registry). A re-broadcast of an unchanged decision keeps the list of
devices already written the card; a changed one writes every eligible device again. It is written only to `Paired` connections of an Act iPhone or iPad
that holds Act now and that host's last report accepts: when it arrives, when the host reports acceptances, and when
such a device (re)connects. It is never on the broadcast channel, so the push engine never sees it. It is never
logged and never in diagnostics, except as a count.

**What never happens.** A work host never sends or approves from a device, is never asked where an action stands, and its
decision text never reaches a TCP peer, a routed peer, the operator app, a watch, the push engine, a log or the
activity log. `decision_resolved` from it never names the device.

**Answer race.** The executor checks the gate, writes the activity record, and the registry re-checks the gate **and that
the device is still accepted** under its own lock just before the answer applies (either failing is `focus_closed`, the
request stays open). This holds for
the primary's own decisions, a personal satellite's and a work satellite's.

**Mixed versions.** An older work daemon never sends a card and drops a decide (the primary times the action out as
before): the phone shows "Answer it on <host>", since `you_may_answer` is false without a card. An older primary never
forwards a decide to a work host. A newer work daemon under an older primary sends a card the older
primary cannot decode: `ServerMsg` has no catch-all variant there, so the whole uplink frame fails to parse and is
counted as junk against the publish bucket (still dropped, and nothing is held or shown).

