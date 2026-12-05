# Approvals from devices

An accepted **Act** phone or iPad can see a tool-permission prompt a session on a personal Mac is holding, in full,
and answer it with a signed **Allow once** or **Deny**. An Allow from a phone is code execution on that Mac, so this
page is the contract: the rule, the wire, the gate order, the Deny-only table, the digest and the threats.
(The operator reversed the old rule D2 on 2026-12-05. Until then no device could answer a tool prompt.)

Daemon only (slice 1a). The Mac app's switch and "Allowed from <device>" text are slice 1b; the phone's card and
signing are slice 1c. The operator-facing parts of Act (grant, accept, activity) are in the
[README](../README.md#act-tier-letting-a-phone-send-to-sessions-grant-only) and [device-activity.md](device-activity.md).

## The rule

* **Which prompts.** Only in a focus the device can already send to: Act tier, accepted on that Mac under its
  current key, personal egress, transcripts shared, not sensitive, not protected, the per-focus device switch on,
  not network-steered. On top of that the Mac's **"Approvals from devices"** switch must be on: `[devices]
  approvals_from_devices = true` in `config.toml`, **off by default**. Only a human at that Mac turns it on: the
  Mac app's click (the operator nonce) or a hand edit (which applies on the next start, like every config key).
* **Answers.** `allow_once` and `deny`, nothing else. Never "this session", "always allow", Deny with a note, Deny and
  stop or a batch answer. The verb has no field that could carry one, and an answer that is not one of the two
  decodes `unknown` and is refused `malformed` before the signature is looked at.
* **Protected repositories are never answerable.** Protected means protected **on that Mac after
  `phi_repos_exempt`** (`PhiScope::tag_is_shareable`): the built-in names plus `phi_repos`, minus the exemptions.
* **Binding.** The signature covers the request (card id), a digest of the exact text shown, the answer and a nonce.
  A changed, replaced or re-issued prompt cannot be approved. An answer not delivered within **60 s** of signing
  expires. First answer wins between the Mac and a device (and between devices); the loser is told who answered.
* **Audit with closed facts.** No command text in Device activity or in any log line. The approvals audit (local, it
  already holds tool inputs) names the device as `by_window = "device:<name>"`.

## The wire

Every new enum has `#[serde(other)] Unknown`. The committed fixtures are `tests/fixtures/act/` (built by
`tests/act_approvals_golden.rs`); parts 1b and 1c decode them.

* **Opt in:** `session_attach` gains `approval_cards: bool` (omitted when false). Only an attach that sets it can be
  sent cards or the approvals gate; an older app sees exactly what it saw.
* **Gate:** `session_device_gate` gains `approvals`: `open`, `switched_off`, `not_accepted`, `focus_closed` or
  `primary_host` (a focus the primary hosts; devices never act on it).
* **Card:** `session_approval_card { tag, host, card }` (satellite, over the routed attach, to that one device). The
  card holds the exact `display`, never the raw `input`, `options`, session-rule candidates, repository root,
  environment values, the reason's rule text or the persisted rules. It is re-sent (same card id, nonce and digest)
  when its preview counts arrive, and it ends with the existing `session_approval_stall` for the same `stall_id`.
* **Answer:** `device_act_approve { host, tag, card_id, card_digest, nonce, answer, proof }`, signed with kind
  `"approve"` over the usual canonical bytes; the body hash is over `"{card_id}\n{card_digest}\n{answer}\n{nonce}"`.
  The result is the existing `device_act_result`: `answered` (`choice`, `by`), `answered_elsewhere` (`by` is the Mac's
  host name or the other device's name) or `refused` with a closed `reason`.
* **New refusals:** `approvals_off`, `request_changed`, `timed_out`, `deny_only`, `not_pending`.
* **Switch (operator app only):** `device_approvals_set { request_id, enabled, operator_nonce }`,
  `device_approvals_get { request_id }`, answered and broadcast to the operator app's connections as
  `device_approvals_state { request_id, enabled, error }` (`not_operator_app`, `save_failed`). Feature flag
  `device_approvals_v1`, advertised to local peers only.
* **Device activity:** `approved_request` and `denied_request`; a refused approve is `refused_action` with its
  reason. The approvals audit adds `device_approval_refused { tag, card_id, device_id, reason }` and
  `device_approvals_switched { enabled, by: operator_app | config }`.

## Who is sent a card, and who may answer

`device_approval_gate(relay, forwarder, tag, device_id)` in `src/ipc/uplink.rs` is the one function both card
emission and the executor use, so a card is shown exactly when an answer would be taken. In order:

1. this satellite is personal;
2. the switch is on, else `switched_off`;
3. the device is accepted here now under its current key, else `not_accepted`;
4. `Forwarder::attach_allowed(tag)` (shares transcripts, not protected after `phi_repos_exempt`, not sensitive).
   **This is the one line that changes when session sharing lands** (if sharing adds its own predicate instead, call
   that here);
5. the per-focus device switch is open;
6. the focus is not network-steered.

Steps 4 to 6 failing is `focus_closed`. The primary delivers a card (and a gate that carries `approvals`) only to a
live attach that asked for cards, from a paired device that holds Act now and that the host's last report accepts,
from a personal host, and only if the card passes `card_safe`; otherwise the frame is dropped and counted
(`ReplyDrop::ApprovalCard`). `session_approval_card` is its own `ServerClass::ActCard`: `may_receive` answers false for
every `PeerTrust`, so no broadcast, subscription, replay or snapshot path carries it. It is never published on an
uplink.

## Checks on an answer, in order

Primary (`act/primary.rs`): `not_act`, `host_unreachable`, `egress_metadata`, `not_accepted`, shape (`card_id` 43,
`card_digest` 43, `nonce` 22 base64url characters, a known `answer`, an action id: else `malformed`), `bad_proof`,
freshness (60 s, 10 s ahead), rate limits (an approve spends the hourly allowance, not the 2 s message bucket).

Satellite (`act/executor.rs`), again, on its own clock and record: personal; shape; accepted (`not_accepted`,
`revoked`); the signature over **this satellite's own host name** against the pinned key; an action id already seen
answers its recorded state; freshness at 60 s; rate limits; the approvals gate (`approvals_off`, `not_accepted`,
`focus_closed`); a durable `received` record; then `ApprovalBroker::answer_from_device`, which decides the rest
atomically under the broker's lock, from the held entry itself:

* no held request with that card id: the recent-endings ring says `answered_elsewhere` (with who and what),
  `timed_out`, or `not_pending`;
* held, but the nonce differs, the digest of the **currently held** request differs, or the signature is older than
  the request: `request_changed`;
* an Allow for a Deny-only prompt: `deny_only`;
* otherwise the broker resolves it with its own Allow-once or Deny (a device never supplies a decision kind), writes
  the audit with `by_window = "device:<name>"`, and broadcasts `approval_resolved` with `by_device`.

The nonce is 16 random bytes made when a request is first held and never reused; a re-issued request is a new held
entry with a new nonce. The Mac's own answer to a request a device already answered gets the existing
`AlreadyResolved`.

## Deny-only

Deny is always allowed (it fails safe and unblocks the session). An Allow is refused `deny_only`, and the card says
why, for (precedence in this order, `src/approvals/device.rs`):

| Reason | When |
|---|---|
| `too_long` | over 4,000 Unicode scalars across all lines, or over 80 lines (no text is sent: `text_omitted`) |
| `hidden_characters` | direction controls, zero-width and other format characters, control characters except `\n` and `\t`, unusual spaces (U+00A0, U+2000-200A, U+3000...) |
| `secret` | the chat redactor would change the text or the working folder; the card carries the **redacted** text |
| `stays_on_host` | a safety-check or settings-write prompt, or a tool that needs Claude Code's own interface (`ExitPlanMode`, any `AskUserQuestion` that reaches here) |
| `remote_command` | a remote or production command: after joining line continuations, the production-shell guard's marker on the whole text or any line, an MCP `remote_shell` tool, a command the tokenizer cannot read whole, or any word, nested commands included, whose basename is one of `ssh scp sftp mosh kubectl aws session-manager-plugin tmux gcloud` |

A watch row will show less than a phone does; slice 1 has no watch cards, and `deny_only_for` for a watch device
returns `too_long` for everything.

## The card digest

`card_digest` = base64url (no padding) of SHA-256 of these UTF-8 bytes:

```
nostromo-approval-card/1\n
{card_id}\n{nonce}\n{created_at_ms}\n{tool_name}\n
{byte_len(cwd)}:{cwd}\n                      (cwd "" and length 0 when absent)
{text_omitted ? 1 : 0}\n
{line_count}\n
then for each display line, in order:
{kind}\t{cont ? 1 : 0}\t{byte_len(orig)}:{orig}\n
```

`orig` is the line's segments with every `invisible` segment put back as its code point (the display's own
`original_text`), for every line. The preview is **not** in the digest: its counts change while counting. The phone
hashes what it rendered and never echoes the daemon's digest. The vectors are `approval-card-digest-*.json`.

## Threat notes

* The phone to primary hop is plain `ws://` with a bearer token (D8). A party that can read LAN traffic can read a
  card, as it can read transcripts today. It **cannot** forge an Allow: the satellite checks the Secure Enclave
  signature against the key it pinned when its human accepted the device. Per-Allow Face ID is enforced by the phone
  app; the Mac cannot verify it beyond the key's own `.userPresence` policy.
* The satellite trusts the primary's `device_id` on a routed attach only to decide whether to **show** a card (a
  read). An answer is always verified by signature on the satellite.
* The switch lives in `config.toml`, which a local agent with file access could edit. That takes effect only after a
  daemon restart, like every config key. The Mac app's switch is the person-only way to change it live (it writes the
  file first and applies the change only if the write worked).
* A routed attach has always been sent a focus's tool calls in its transcript (the chat-redacted `session_turn*`
  frames). A card adds the full approval view, not the first sight of the command.

## Install order

Install the daemon on the primary (Tokyo) and on the satellites (Kobe, Sendai). With the switch **off** nothing
changes. An older app never sets `approval_cards` and sees what it saw; an older primary does not pass the flag on,
so a newer satellite sends it no card; an older satellite refuses the new verb.
