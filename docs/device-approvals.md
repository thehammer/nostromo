# Approvals from devices

An accepted **Act** phone or iPad can see a tool-permission prompt a session on a personal Mac is holding, in full,
and answer it with a signed **Allow once** or **Deny**. An Allow from a phone is code execution on that Mac, so this
page is the contract: the rule, the wire, the gate order, the Deny-only table, the digest and the threats.
(The operator reversed the old rule D2 on 2026-12-05. Until then no device could answer a tool prompt.)

Daemon only (slice 1a). The Mac app's switch and "Allowed from <device>" text are slice 1b; the phone's card and
signing are slice 1c. The operator-facing parts of Act (grant, accept, activity) are in the
[README](../README.md#act-tier-letting-a-phone-send-to-sessions-grant-only) and [device-activity.md](device-activity.md).

Answering a decision a session asked (`nostromo.ask_decision`) from a device is the sibling feature, with its own
switch: see [device-decisions.md](device-decisions.md). Starting Perri's review and answering her decisions from a
device is another, also with its own switch: see [perri-from-devices.md](perri-from-devices.md).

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
* **Gate:** `session_device_gate` gains `approvals`: `open`, `switched_off`, `not_accepted`, or
  `focus_closed`. (A focus the primary itself hosts gets no card: devices never act on it. There is no gate value for
  it.)
* **Card:** `session_approval_card { tag, host, card }` (satellite, over the routed attach, to that one device). The
  card holds the exact `display` and, for Bash, `extras` (`[{name, value}]`, sorted by name: every Bash input field
  other than `command` and the model's own `description` label, such as `timeout` and `run_in_background`; values
  as text; empty for every other tool), never the raw `input`, `options`, session-rule candidates, repository root,
  environment values, the reason's rule text or the persisted rules. A `protected_target` card may also carry
  `protected_name`, one of `claude_json`, `claude_folder`, `nostromo_folder`, `claude_local_md`, `claude_md`,
  `agents_md`, `mcp_json` or `nostromo_config`, and omitted otherwise. It is a closed value, never text from the
  request, and it is not in the card digest. It is re-sent (same card id, nonce and digest)
  when its preview counts arrive, and it ends with the existing `session_approval_stall` for the same `stall_id`.
* **Answer:** `device_act_approve { host, tag, card_id, card_digest, nonce, answer, proof }`, signed with kind
  `"approve"` over the usual canonical bytes; the body hash is over `"{card_id}\n{card_digest}\n{answer}\n{nonce}"`.
  The result is the existing `device_act_result`: `answered` (`choice`, `by`), `answered_elsewhere` (`by` is the Mac's
  host name or the other device's name) or `refused` with a closed `reason`.
* **New refusals:** `approvals_off`, `request_changed`, `timed_out`, `deny_only`, `not_pending`; a phone clock more than
  10 s behind the card's creation is the existing `clock_skew`.
* **`deny_only` kinds on the card:** `too_long`, `hidden_characters`, `secret`, `settings_write` (new in the Perri
  round), `protected_target`, `stays_on_host`, `remote_command`, `unchecked_command`, `wrist_limit` (a watch's card only), plus `unknown` for a kind a newer
  daemon adds.
* **Switch (operator app only):** `device_approvals_set { request_id, enabled, operator_nonce }`,
  `device_approvals_get { request_id }`, answered and broadcast to the operator app's connections as
  `device_approvals_state { request_id, enabled?, error }` (`not_operator_app`, `save_failed`); `enabled` is **omitted**
  on a `not_operator_app` refusal, so a plain local peer is not told whether the switch is on. Feature flag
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
* held, but the nonce differs or the digest of the **currently held** request differs: `request_changed`;
* the signature is dated more than 10 s before the request was created (the phone's clock is behind): `clock_skew`
  (never `request_changed`; the nonce and the digest, which holds `created_at_ms`, are what bind an answer);
* an Allow for a Deny-only prompt: `deny_only`;
* an Allow signed before the gate last opened for that device on that focus (`not_before_ms`, from the satellite's
  record of what the attach was offered), or while its cards were withdrawn: `request_changed`, with **no** clock
  tolerance (a tolerance could let a signature from before a withdrawal through; the phone looks again and signs
  afresh). The nonce and digest checks and `clock_skew` come first. A Deny is the safe direction and is not held to it.
* otherwise the broker resolves it with its own Allow-once or Deny (a device never supplies a decision kind), writes
  the audit with `by_window = "device:<name>"`, and broadcasts `approval_resolved` with `by_device`.

**A refusal is final.** Every refusal of an approve after the signature is known to be the accepted device's
(satellite: acceptance, freshness, rate limit, the gate, a card never offered to a live attach, a log that could not be
written; primary: everything it refuses before forwarding except `bad_proof`) is recorded under that (device id, action
id) like an answer, and a repeat of the same frame is told that refusal and never decided, after the gate opens again
or the acceptance is restored. The record is kept 10 minutes (`ACT_DEDUPE_TTL`) while a proof is valid 60 s, so a replay
at 59 s and at 61 s gets the recorded reason. The satellite's record is reloaded from the activity log (a line of kind
`approved_request`/`denied_request` with result `refused` and no `received` line before it: ids, tag, result and reason
only, never card text, nonce or digest); the primary's is in memory only. The satellite's refusal lines for a
verified device are written outside the per-window flood gate, except `rate_limited`, which is gated (so a flood
cannot fill the log; its finality then holds in memory only: a `rate_limited` refusal beyond the first few of a window
is not in the log, so the only window in which a restart lets its frame through is the 60 s the proof is valid; the
first refusals of each window are written and do survive a restart, and a test pins both). The primary's remembered
refusals are capped **per device** (256), so one device flooding refusals only pushes out its own older entries, never
another device's; the satellite's "signed before the gate opened" check stays the backstop for any entry that was
pushed out. A refusal of a frame whose signature does not verify for a device this Mac knows (`not_accepted`,
`revoked`) is told but not remembered, so nobody can use up a device's action ids without its key.

**What the satellite records of an offer.** One record per live attach of a device on a focus: the time its gate has
been open without a break and the cards queued to that attach. A card counts as offered to the device if **any** live
attach holds it, and the **earliest** open time among those attaches is the one an Allow's signing time is compared
to: the device has been entitled to the card since then without a break, and if the gate closed in between, the
closure cleared every attach's record, so the earliest can never predate a withdrawal. An attach ending removes only
its own record. A card the attach's view counts as sent but whose record is missing (the executor side cleared it
when an approve arrived with the gate closed) is sent again at that attach's next look, with the same card id, nonce
and digest, never left unsent. The consequence for the person: after a quick switch off and on (inside the attach's
one-second look) the card returns on the phone and a new Face ID is needed; nothing ran from the tap that was
refused while the switch was off. A sequential re-attach costs at most one `request_changed`, for an answer signed
before the re-attach; the next signature is taken.

Known residual: the "signed before the gate opened" comparison is against this Mac's clock with a 10 s freshness
allowance for the phone's; a phone whose clock runs fast could have a signature made just before a withdrawal
accepted within that allowance.

The nonce is 16 random bytes made when a request is first held and never reused; a re-issued request is a new held
entry with a new nonce. The Mac's own answer to a request a device already answered gets the existing
`AlreadyResolved`.

## Deny-only

Deny is always allowed (it fails safe and unblocks the session). An Allow is refused `deny_only`, and the card says
why, for (precedence in this order, `src/approvals/device.rs`):

| Reason | When |
|---|---|
| `too_long` | over 4,000 Unicode scalars (newlines not counted) or 80 lines, **measured on the request itself** (for Bash the command; for every other tool all the strings in its input) and on the display; also whenever the display is not the exact rebuild of the request's input, is the placeholder for a command over 32 KiB, or is `unparsed` (a command the tokenizer cannot read whole). No text is sent: `text_omitted` is true |
| `hidden_characters` | direction controls, zero-width and other format characters, control characters except `\n` and `\t`, unusual spaces (U+00A0, U+2000-200A, U+3000...), in the text or in an extra |
| `secret` | the chat redactor would change the text, an extra or the working folder; the card carries the **redacted** text |
| `settings_write` | a write to Claude's or Nostromo's own configuration: a `settings_write` reason from Claude Code; a Write, Edit, MultiEdit or NotebookEdit whose path (normalised: `~`, `$HOME`, relative to the session's cwd, `.` and `..` resolved lexically, case-insensitive) is a protected target or cannot be read; or a Bash request with no readable `command`. A protected target has a `.claude` or `.nostromo` component, or is `~/.claude.json`, `CLAUDE.md`, `CLAUDE.local.md`, `AGENTS.md`, `.mcp.json`, or Nostromo's `config.toml`. The phone says "Changes to Claude's or Nostromo's own settings stay on <host>" |
| `protected_target` | the same check and precedence, for anything else it holds back: a Bash command that names a protected target at all (also in a redirection, `tee`, `cp`, `mv`, `sed -i`, `install`, `ln`, a quote-split name, or a glob that could match one) or runs from inside such a folder, and any other tool carrying a protected path. The check cannot tell a read from a write. The phone says "Touches a protected location (`.claude`): Allow it on <host>", or without the parentheses when `protected_name` is absent (a glob or an unresolvable path). If several names match, the first in the order of "The wire" is sent; for Bash the working folder is looked at before the command. One Allow here could write an allow-everything rule, so it never leaves the Mac |
| `stays_on_host` | a safety-check prompt, `dangerouslyDisableSandbox` set on a Bash command, or a tool that needs Claude Code's own interface (`ExitPlanMode`, any `AskUserQuestion` that reaches here) |
| `remote_command` | a remote or production command (see the table below). The phone says "Remote and production commands stay on <host>" |
| `unchecked_command` | nothing shows a remote command, but part of what it runs cannot be checked (see below). The phone says "Too complex to check here: Allow it on <host>" |
| `wrist_limit` | **a watch only**, after every reason above (a request the phone would mark keeps that reason on the watch): a tool not on the watch's allow-list (`WATCH_ALLOWABLE_TOOLS`, today exactly `Bash`; so every file write or edit, every MCP tool, any tool added later and any other spelling or casing of a name); an `rm` / `rmdir` / `mv` preview; a command (the display reassembled) that is not exactly one line or is over 120 Unicode scalars; or more than 280 Unicode scalars in the display's text (each line's original text, as the digest hashes it), the working folder and every extra's name and value together. One rule function, run on the request by the host and again on the card by the primary before a watch is given it (see "Mixed versions" in [device-watch.md](device-watch.md#mixed-versions)). The full text is sent (`text_omitted` is false); the words "Too long for your watch" belong to the watch app |

### The remote-command rule is best effort

`remote_command` and `unchecked_command` come from one rule that reads the command with a tokenizer and a few
patterns. It closes the cheap dodges; it cannot close
every one. **The operator's review of the exact text on the card is the control**, not this list.

| Caught (Deny-only) | Not caught (the operator must read it) |
|---|---|
| any word, nested commands included, whose basename is `ssh scp sftp mosh kubectl aws session-manager-plugin tmux gcloud terraform terragrunt tofu opentofu helm az` | a remote tool under another name (a renamed or wrapped binary, an alias, a script that calls one) |
| the production-shell guard's markers, after joining line continuations; an MCP `remote_shell` tool | a script file or Makefile target that does the remote call |
| a word in command position that starts with `$` or a backtick (`$PROG host`, `$(which ssh) host`) | a command word built from several pieces the tokenizer reads as plain text |
| an interpreter with inline code: `python`/`python3.x` `-c`, `perl -e/-E/-pe`, `ruby -e`, `node -e/--eval/-p`, `php -r`, `osascript -e` | an interpreter running a file that does the remote call, `python -m` with a remote module, other interpreters (`lua -e`, `awk` system calls...) |
| a pipe into a shell (`\| sh`, `\| sudo bash -s`, `\|& zsh`) and `base64 -d ... \|` | other decoders into a shell (`xxd -r`, `openssl enc -d`) |
| an `AWS_*`, `AZURE_*`, `GOOGLE_*`, `GCLOUD_*`, `CLOUDSDK_*`, `KUBECONFIG`, `KUBE_*`, `TF_*`, `SSH_*` or `DOCKER_HOST` assignment anywhere in the command (so `AWS_PROFILE=prod ls`, `export KUBECONFIG=x`, `env AWS_...=x cmd`) | credentials passed through a file the command only reads |
| a command the tokenizer cannot read whole (`too_long`, with no text sent) | |

Within the caught column, `unchecked_command` is: a command word starting with `$` or a backtick or built from
expansions, inline interpreter code, a pipe into a shell, `base64 -d ... |`, and text too large for the guard to
scan. Everything else there is `remote_command`, which wins when both are present, wherever each sits. A remote
call written only inside inline code (`python3 -c 'os.system("ssh h")'`) is therefore `unchecked_command`, unless the
guard's markers show in it.

The protected-target Bash rule (`protected_target`) is best effort in the same way: a path assembled in a variable
(`d=.cla; d=${d}ude; echo x > $d/settings.json`) is not seen. The card shows the exact text, and the Mac's own
guards still apply. `/var` and the other system folders are not part of this check (they only limit which approval
rules may be remembered).

Mixed versions:

| Mix | Result |
|---|---|
| New daemon, old app (`protected_target`, `unchecked_command`) | Deny only, "This kind of request stays on <host>" |
| New session host, old primary | the primary passes the kind on as `unknown` and drops the name: same words, Deny only |
| Old daemon, new app | `settings_write` and its sentence |
| New app, unknown or malformed `protected_name` | the sentence without a name; the card still decodes |

A watch holding Act is sent the same cards as a phone, judged by `deny_only_for(Watch, …)`: the phone's table, then
the wrist row. Its answers arrive over the watch's HTTP path ([device-watch.md](device-watch.md)) and are the same
signed verb, checked the same way on the satellite (the answer-time check runs `deny_only_for` with the device's kind
from the satellite's own record, so a watch's Allow for a wrist-limited card is refused `deny_only`).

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
then {extra_count}\n
then for each extra, in name order:
{byte_len(name)}:{name}\t{byte_len(value)}:{value}\n
```

`orig` is the line's segments with every `invisible` segment put back as its code point (the display's own
`original_text`), for every line. A card with no extras ends with `0\n`. The preview is **not** in the digest: its counts change while counting. The phone
hashes what it rendered and never echoes the daemon's digest. The vectors are `approval-card-digest-*.json`.

## The Mac

Settings ▸ Devices has the "Approvals from devices" switch (`PersonPressButton`, gated by
`HumanGesture.permit` through `TerminalInputGuard.allowsControl`). Turning it **on** needs a person's click on
that Mac: an Accessibility press with VoiceOver off, a synthetic or app-control event, a stale event and a
missing event send nothing, and the line under the switch says "Turn this on with a click on this Mac". Turning
it off never asks. The switch only ever shows the daemon's last `device_approvals_state`; a click sends
`device_approvals_set` and waits for the state frame. Without `device_approvals_v1` it is disabled with "Needs
an updated Nostromo daemon".

When a device answers, the Mac card resolves in place to "Allowed from <device> · <time>" or "Denied from
<device> · <time>" (a question reads "Answered from <device>"), the conversation's tool row reads the same, and
the Approvals log's Outcome column names the device. Any other outcome with a device name drops the name. A Mac
click that loses the race reads "Already allowed from <device>" / "Already denied from <device>".

## Push

Slice 2 (daemon part): the primary's push engine (`src/push/`, see [prds/push-relay.md](prds/push-relay.md),
"Approval request") notifies a phone when a request it could answer is waiting, so it need not have the app open.

* **When (D1).** Only for a **satellite** session whose focus-level gate is open (steps 1, 2 and 4 to 6 above:
  personal, the switch on, attachable, the per-focus switch on, not network-steered) with a request held, and only
  to a device for which step 3 holds on the primary: it holds Act now and the host's last acceptance report accepts
  it (the router's own card rule, `HubApprovalEligibility` in `src/ipc/device_hub.rs`), and the host publishes the
  session under its real tag right now. A request no device could answer (switch off, kept, protected, work host,
  not accepted, a session on the primary) pushes nothing: it stays red on the Mac and a "Needs you" row in the
  Queue. A Deny-only request pushes the same (D3): the engine never learns which requests are Deny-only.
* **What it says (D2).** `Approval · <host>[ · <repo>]` / `<Agent> is waiting for your approval[ · <n> requests]`
  (`<n>` ≥ 2, the count when sent); withdrawn in place, silently, as `<Agent> no longer needs you`. The agent is the
  fixed set (else *A session*); the repository only under the personal-host, non-work-owner rule. No tool, tool
  kind, command, path, working directory, card id, stall id, nonce, digest or tag can be expressed
  (`vocab::conforms`).
* **The facts on the uplink copy.** A personal satellite's uplink stamps four optional fields on its copy of
  `approval_pending` after the forwarder shaped it: `devices_may_answer` (`focus_approvals_open` is open and the
  count is above zero; the **same** function `device_approval_gate` calls, so there is one rule), and, only with it,
  `agent_class`, `repo`, `repo_owner` (the focus's `origin` remote, read locally). The Mac's own broadcast is
  unchanged. The value follows the gate without a new request: every held count is judged again every 3 s
  (`APPROVAL_RECHECK`) and re-sent when its facts change; a reconnect replays it as the gate is now; a session that
  was kept or marked while a request was held is told `count: 0` once it may be published again. A work satellite
  never stamps them or re-checks them (its metadata copy is rebuilt field by field; its tags are pseudonymous, so a re-check would re-send every 3 s). A project path whose `git` remote could not be read is asked again after 60 s.
* **Who strips them.** The primary's ingest check refuses an `approval_pending` whose facts are inconsistent (a fact
  without `devices_may_answer`, `devices_may_answer` with nothing held, a repository or owner out of shape) from any
  host, drops them from a work host's frame, and keeps them only for a personal host. `peer::outbound` removes them
  for **every** peer trust, so no phone or Mac is ever sent them; only the in-process push engine, which reads the
  broadcast channel, sees them.
* **Eligibility per device.** One item per session. It is pushed, listed in `push_waiting` and counted in the badge
  only for a device that registered `capabilities.approvals` (an older phone cannot decode the kind), has the
  "Approvals" kind switch on (D6, default on) and passes the eligibility above. One filter feeds all three, so they
  always agree.
* **Timing (D4).** Due 30 s after the session's first held request (`[push] approval_grace_secs`); answered at the Mac
  in that time, nothing is sent. Time-sensitive, priority 10, expiring 15 min after sending (`APPROVAL_TIMEOUT`).
  Never coalesced, never counted toward a burst; held by quiet hours and counted in the Summaries (the passive "is
  waiting" restore update below is not an alert: it goes out in quiet hours too, silent like a withdrawal). Nothing is
  sent to a device attached to the session with cards (its end corrects only the badge; a restore update waits until
  it detaches, see below). A re-ask within 2 min of the
  session's last audible alert is passive. The collapse id stays the session's for 10 min after its item ends, so a
  re-ask replaces its own notification. `mutable_content` is always false: the extension never runs for it. Already
  waiting when the engine first heard from the host (10 s, a restart or a reconnect): counted, not pushed (D8).
* **Episodes and reconnects.** A request is an *episode*: the session plus its start time. A device is alerted at most
  once per episode, whatever happens to the host's uplink in between; a genuinely new request (a new start) follows the
  30 s grace and the 2-minute quiet re-ask. While the host's uplink is down, or up but not yet settled (its Act report
  and its published tags not yet back), whether a device may be told is *unknown, not no*: a notification already sent
  is left as it is, nothing is posted, and the item stays in the badge, for at most 10 minutes (the engine forgets a
  silent host after the same time). Past that the notification is withdrawn once, passively. If the host returns and
  the request still waits, nothing is sent; if it is gone, one passive withdrawal. An item that comes back after being
  withdrawn (the host stayed connected; see below) is restored by one passive in-place update (a host forgotten for
  10 minutes is "first heard" again: D8). A real
  withdrawal with the host connected (answered, switch off, session kept, acceptance removed) is sent at once.
  The one ceiling, in `DeviceSchedule` (`schedule::Budget`): per approval session, at most 4 *badge-only corrections* per
  10 minutes, and 24 per device. It never counts a new request's own announcement: every genuinely new waiting request
  the phone could answer gets exactly one post (audible after the 30 s grace, or the silent in-place update for a re-ask
  within 2 minutes), however many came before. A flap cannot produce one (a reconnect sends a request the phone was told
  about straight to "counted"), and genuine re-asks are bounded by the 30 s grace (about two a minute per session at
  most). Eligibility that flaps while connected is bounded by the cap on the corrections it causes, which genuine new
  requests never reach. A request is marked told only when its post is handed to the publisher; if it cannot be (nothing
  to render) it stays untold and is retried at the next evaluation, and its end is then a badge-only correction, never
  "no longer needs you". A withdrawal of a delivered notification is not counted (an answered request must always
  clear the lock screen). **A request that returns after its notification was withdrawn** (kept then shared again,
  acceptance removed then restored; the phone's own Approvals kind switch off then on; the Mac's "Approvals from devices"
  switch, the session's device switch or network steering off then on, for as long as the request is still held, up to the
  10-minute memory) gets ONE passive in-place update, "<Agent> is waiting for
  your approval" (no sound), so the lock screen and the badge are true again: at most one per (request, withdrawal)
  pair, counted in the badge-correction budget. The Mac's switches keep the request's start while the session still
  holds a request (the count ends the episode only when it reaches 0), so the return is the same request, never a
  second audible alert. The update is not sent to a device attached to that session with cards (the card on screen
  already says it); if the request still waits when the device detaches, the one update is sent then. With the budget spent the update waits until the request has stayed
  back for 30 s, so a fast flap posts nothing more and the last post is true once it stops (shared: "is waiting";
  kept: "no longer needs you"); in between, the lock screen may be wrong for at most 30 s. After 10 minutes absent
  the memory of the alert is gone and the returning request is new: a second time-sensitive alert.
* **`host_settled`.** It needs the host's acceptance report. A personal satellite answers every roster with a report
  (empty when no device is accepted), so it settles on connecting. One with no acceptances store never reports and
  never settles: harmless for pushes (no device is accepted there), and it holds only its own items, never another
  host's.
* **The tag in `push_detail`.** `push_detail` for an approval item never carries text; it carries the session's
  `tag` only to a device that may answer it; to a device that may not be told about the item, it answers like a stale reference (not waiting), as `push_waiting` does; so the phone's app can open that chat after a tap. The tag never goes to
  Apple or into a log line at INFO or above.
* **What never leaves.** Request text, tool, command, path, cwd, card, stall, nonce, digest: none reaches an APNs
  request, the sent log, the devices file, `push_waiting`, `push_detail` or a phone's frames
  (`tests/push_approval_privacy.rs`).

## `perri_queue`: changing the Perri queue from a device

A seventh signed Act verb lets an accepted Act iPhone or iPad **defer, ignore, hold or unhide** a PR in the
operator's Perri queue (a manual state; see [perri-queue.md](perri-queue.md), "From a phone"). It changes a note in
the primary's own store. Nothing is written to GitHub and no check, review or merge changes.

* **Frame.** `device_act_perri_queue {host, op: defer|ignore|hold|unhide, repo, number, reason?, deferred_to?, until?,
  resurface_on_new_head?, until_head_changes?, proof}`. `host` is the primary's `Welcome.host`. The envelope is the
  usual `nostromo-act/1\n{kind}\n{device}\n{host}\n{tag}\n{action_id}\n{created_at_ms}\n{body_sha256}` with kind
  `perri_queue` and tag `perri` (the verb is about no session).
* **Body.** `{op}\n{repo}\n{number}\n{until or "-"}\n{flags}\n{b64url sha256(reason or "")}\n{b64url sha256(deferred_to or "")}`.
  `flags` is `resurface_on_new_head` then `until_head_changes`, each `0` or `1` (an absent flag is its default,
  `1`). The reason and `deferred_to` are signed as digests: change either after signing and the proof is `bad_proof`.
  An argument the verb does not take (a `deferred_to` on a hold) is `malformed`.
* **Primary only.** The queue's states live on the primary (Q2b), so the primary runs the verb itself, through the
  same local executor a decision of its own sessions uses. A `host` naming a satellite or a work Mac is refused
  `host_unreachable`; it is never forwarded and a satellite that is sent one anyway refuses it.
* **Gate order.** The device holds Act on the primary now (else `not_accepted`); the proof (`bad_proof`); replay (the
  recorded result is returned, nothing is applied twice); freshness, 60 s like an approve (`expired`, `clock_skew`);
  the daemon's own `perri_curation::validate` bounds (a reason over 140 characters is `too_long`; a line break, a hidden
  character, a bad `deferred_to` or `until` is `malformed`); then the store applies it, recorded as set by the
  operator under the device's name. The store's own refusals map to `not_found` (the PR is not in the ledger),
  `no_effect_on_checks` (an unhide of a row waiting on its checks) and `perri_off` (the queue is not running).
* **Answer.** `device_act_result` with state `answered` and the queue's `revision` after the change, or `refused` and
  one of the reasons above. A write that cannot reach the primary's store is never made anywhere else.
* **Face ID per action.** The phone asks for Face ID for each signed action, as for every Act verb. There is no
  standing approval and no unsigned device path.
* **Advertised.** `Welcome.features` lists `act_perri_queue_v1` only on a primary whose store is in `Home` mode; a
  satellite, a work Mac and a primary with the queue off do not.
* **Log.** The Device activity log row is kind `changed_review_queue` with a closed `op` word (a refusal after the
  change was recorded as received keeps the `op` on its `refused_action` row). Like every Device activity row it
  names the device; it never holds a repo, a PR number, a reason or a person.

## Threat notes

* The phone to primary hop is `wss://` pinned to the daemon's key once the phone is secured, and plain `ws://`
  with a bearer token until then or for an older app (D8; see [device-tls.md](device-tls.md)). A party that can
  read LAN traffic can read a card sent over plain `ws://`, as it can read transcripts there. It **cannot** forge an Allow: the satellite checks the Secure Enclave
  signature against the key it pinned when its human accepted the device. Per-Allow Face ID is enforced by the phone
  app; the Mac cannot verify it beyond the key's own `.userPresence` policy.
* The satellite trusts the primary's `device_id` on a routed attach only to decide whether to **show** a card (a
  read). An answer is always verified by signature on the satellite.
* The switch lives in `config.toml`, which a local agent with file access could edit. That takes effect only after a
  daemon restart, like every config key. The Mac app's switch is the person-only way to change it live (it writes the
  file first and applies the change only if the write worked).
* A satellite's acceptance report is applied by the primary in the order of that uplink's frames (inline in
  `UplinkSession::read`, as `publish` is), so a card sent right after the report is judged against it.
* A card the forwarder withheld for a reason that can pass is offered again at the next look; one that fails
  `card_safe` is given up on for that card's lifetime and counted (`UplinkRelay::cards_withheld`, never its content; the daemon's diagnostics carry it as the number
  `device_approval_cards_withheld`, present on a satellite only).
* A routed attach has always been sent a focus's tool calls in its transcript (the chat-redacted `session_turn*`
  frames). A card adds the full approval view, not the first sight of the command.

## Install order

Install the daemon on the primary and on the satellites. With the switch **off** nothing
changes. An older app never sets `approval_cards` and sees what it saw; an older primary does not pass the flag on,
so a newer satellite sends it no card; an older satellite refuses the new verb.

See also [Apple Watch devices](device-watch.md): a watch may hold Act and answer the requests that fit a wrist.
