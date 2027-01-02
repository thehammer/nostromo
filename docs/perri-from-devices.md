# Perri from devices

An accepted **Act** iPhone or iPad can **start Perri's review** on a personal Mac and **answer her decisions** with a
signed verb (Approve, Request changes, or Leave for the Mac). Her review then posts to GitHub **as you**. It can also
read one drafted review's full text on demand. This page is the contract: the rule, the wire, the gate order, the
digests, what leaves the Mac, the threats and the install order.

This is the daemon half and the Mac's switch (job 4 of 6 of "Perri from devices"; PRD
`docs/prds/device-chat-and-perri-review.md`, Feature B). The phone is jobs 5 and 6. The decisions themselves, their
store and their posting are [perri-decisions.md](perri-decisions.md). Turning her auto mode on, keeping it on and
turning it off from a device is [perri-auto-mode.md](perri-auto-mode.md). Signed Act verbs in general are
[device-approvals.md](device-approvals.md).

Code:
- `src/data/perri_decisions/device.rs`: the card, `device_answers`, the digests and the review read.
- `src/data/perri_decisions/store.rs`: `answer_from_device`, the atomic decide.
- `src/ipc/act/perri.rs`: the decide body, its shape and `PerriGate`.
- `src/ipc/act/{rules,primary,executor}.rs`: the two signed verbs.
- `src/ipc/uplink_perri.rs`: `device_perri_gate`, the projection publisher and the review read on the satellite.
- `src/ipc/router/perri_routing.rs`: the primary's routing of the read and its targeted reply.
- `src/ipc/device_perri.rs`: the switch.
- Mac: `macOS/Nostromo/UI/Settings/DevicePerriSettingsSection.swift`.
- iPhone and iPad, in the Kit: `Wire/PerriDeviceWire.swift`, `UI/PerriFeedback.swift`; for the start
  `Act/PerriReviewCardModel.swift` and `Act/PerriStartStore.swift`; for the decisions `Act/PerriDecisionDigest.swift`,
  `Act/PerriReviewRendering.swift`, `Act/PerriDecisionCardModel.swift` and `Act/PerriAnswerStore.swift`. Views:
  `PerriReviewCardView.swift`, `PerriDecisionCardView.swift` and `PerriReviewSheet.swift` in `iOS/Nostromo/Views/`.

## The rule

- **Off by default, per Mac.** `[devices] perri_from_devices = false` in `config.toml`. Absent, `false`, or any value
  that is not exactly `true` is off (a bad value warns). The Mac app's Settings ▸ Devices ▸ **Perri from devices**
  switch turns it on, and only with a person's click on that Mac (`PersonPressButton` through `PersonGate` /
  `HumanGesture.permit`). Turning it off is never gated. A change writes `config.toml` first and applies only if the
  write worked. It is audited as `device_perri_switched { enabled, by }` in the approvals audit.
- **Personal hosts only.** A `work` satellite publishes no projection and refuses both verbs (`egress_metadata` on the
  primary).
- **Every action is verified by signature on the satellite**, against the key its human pinned, over its own host
  name. The primary checks first; the satellite checks everything again on its own clock and record.
- **Protected repositories** (PHI): a device may only **Leave** a decision on one. No reasoning and no review text
  leaves the Mac.
- **Never a merge.** No field of any verb can carry text, a prompt, an agent, a PR choice for start, or a merge.

## The wire

Every new enum is `snake_case` with `#[serde(other)] Unknown`. Goldens are in `tests/fixtures/act/`.

### `perri_device_state`: satellite → uplink → primary (retained per host) → paired devices

Devices get it by topic `perri`: a connection with the empty "everything" list (what the shipped app sends) or one
naming `perri`. The notification extension, which names only `terminal`, is not sent it.

```json
{"type":"perri_device_state","host":"mac-b",
 "gate":"open" | "switched_off" | "perri_off",
 "queue_count":27,
 "run":null | {"run_id":"…22…","state":"queued|running|done|failed","failure":null|"github_unreachable|claude_unavailable|perri_stopped|perri_disabled",
               "started_by":{"kind":"mac|device","name":"…"},
               "started_at_ms":…,"updated_at_ms":…,"ended_at_ms":null|…,
               "total":27,"reviewed":6,"decided":4,"left_for_host":2,"waiting":3},
 "decisions":[ PerriDecisionCard, … ],
 "updated_at_ms":…}
```

A card is built by **one function**, `device_card`. Its contents:
- the PRs' repo, number, head, title (≤ 200 characters) and author (≤ 64), after `plain_text` and the chat redactor;
- the counts;
- the reasoning (≤ 280, redacted). It is `""` with `reasoning_withheld: true` when any PR is protected;
- the review's event, whether it has text, how many comments, and `text_withheld` (`protected`, `secret` or
  `too_long`);
- the state, `answered`, `auto_skip`, `not_posted` and `stale_reason`;
- `answers` and `card_digest`.

It **never** carries:
- the draft body, a comment, or a path;
- review ids, the run's `stop_detail`, or anything from the run's transcript;
- a grant id or the confidence.

The list holds open decisions (oldest offered first), then posting ones, then those ended or left in the last 24 hours
(at most 20). At most 50 cards. The frame is ≤ 256 KiB; the oldest ended cards are dropped first.

While the gate is not `open`, the frame says only that: no run, no cards and a queue count of 0. A sensitive Perri
focus on the satellite (the raw registry) publishes `perri_off` with nothing in it, so the frame the primary keeps is
replaced.

The satellite publishes it whenever the run, the decisions, the queue, the switch or the sensitive tags change, at
most once a second. It also publishes every 5 minutes, and once on (re)connect from the uplink's retained cache. The
primary accepts it from personal hosts only. It keeps the last one per host across a dropped link: the `hosts` frame
then says the host is away, and the phone shows "not current". The primary drops it once the satellite is revoked,
removed or no longer personal.

### `perri_review_read` / `perri_review_text`: device → primary → satellite → that device only

```json
{"type":"perri_review_read","host":"mac-b","decision_id":"…22…"}
{"type":"perri_review_text","host":"mac-b","decision_id":"…22…",
 "review":null | {"event":"approve|request_changes","body":"…","comments":[{"path":"…","line":12,"side":"right","body":"…"}]},
 "withheld":null | "protected|secret|too_long|not_open|perri_off|not_accepted"}
```

On the primary, the requester must hold Act now, the host must accept it, the host must be personal, and the read
stays within the status-read rate. The read is then routed to the satellite. Every refusal is answered: `withheld`
says why, or `host_unavailable` does when the host is not connected, is a work host, or the read is over the rate
(`busy`).

The satellite answers with the stored draft, **byte for byte**, only when:
- the device passes `device_perri_gate`;
- the decision is `open`;
- `text_withheld` is null.

Otherwise it answers why not. The draft is never redacted in transit: a draft the redactor would change is `secret`,
and nothing of it is sent.

`perri_review_text` is `ServerClass::ActText`: `may_receive` is false for every trust, so no broadcast,
subscription, replay, snapshot or uplink `Publish` can carry it. It moves only along the targeted reply to the
requesting connection (`targeted_outbound` in `src/ipc/server.rs` lets it through for a `Paired` peer; the general
`outbound` never does). Before it is queued there, the primary checks again that the reply matches the request, that
the host is personal, and that the device holds Act and is accepted. If any check fails it drops the frame, counts it
(`ReplyDrop::PerriText`) and tells the device `not_accepted`. The primary never retains it.

### The digests

`card_digest` = base64url_nopad(SHA-256) of these UTF-8 bytes, over the **projected** values exactly as sent:

```
nostromo-perri-decision/1\n
{id}\n{nonce}\n{offered_at_ms}\n{kind}\n{recommendation}\n
{pr_count}\n
for each PR: {byte_len(repo)}:{repo}\t{number}\t{head_sha}\t{byte_len(title)}:{title}\t{byte_len(author)}:{author}\t{changed_lines or "-"}\t{ci}\t{protected ? 1 : 0}\n
{blocking}\t{minor}\t{nit}\n
{byte_len(reasoning)}:{reasoning}\n
{review.event or "-"}\t{review.has_text ? 1 : 0}\t{review.comment_count}\t{review.text_withheld or "-"}\n
{batch_label or "-"}\n
```

`state`, `answered` (including `by.kind = auto`) and `auto_skip` are not in it: a skip or an auto post never changes
what a signature covers.

`review_digest(answer)` is job 1's `review_digest(&review_for(decision, answer))`, from
`src/data/perri_decisions/digest.rs`. For `leave` it is `nostromo-perri-review/1\nnone\n`.

The phone hashes what it rendered and never echoes the frame's digest. The satellite recomputes both digests from its
own record.

### The two signed verbs

```json
{"type":"device_act_perri_start","host":"mac-b","proof":{"action_id":"…","created_at_ms":…,"sig":"…"}}
{"type":"device_act_perri_decide","host":"mac-b","decision_id":"…22…","card_digest":"…43…","review_digest":"…43…",
 "nonce":"…22…","answer":"approve|request_changes|leave","proof":{…}}
```

- Signed bytes: `proof::action_bytes` with kind `perri_start` / `perri_decide` and tag `perri`. Start's body hash is
  over `perri_start`. Decide's is over `{decision_id}\n{card_digest}\n{review_digest}\n{answer}\n{nonce}`.
- Freshness: start 120 s, decide **60 s**, and `clock_skew` beyond 10 s ahead.
- Result: `device_act_result`.
  - Start answers `run_started { run_id }` or `run_in_progress { run_id }`.
  - Decide answers `answered` (`choice` = the answer, `by` = the device), or `answered_elsewhere` with the winner's
    `by` and `choice`.
  - The posting outcome is not in the result: it arrives as the card's `state`.
- New refusals: `perri_unavailable`, `decision_changed`, `decision_stale`, `not_open`. `perri_off` keeps its code.
- New Device activity kinds: `started_review`, `approved_pr`, `requested_changes`, `left_review`. A line carries a focus
  label `"<repo name> #<n>"` or `"<k> <batch words>"`, and never a title, reasoning or text.

### The switch (operator app only)

`device_perri_set { request_id, enabled, operator_nonce }` and `device_perri_get { request_id }` are answered by
`device_perri_state { request_id?, enabled?, error? }`. The errors are `not_operator_app` (with `enabled` omitted)
and `save_failed`. A local peer sees the feature flag `device_perri_v1`; a network peer never sees it.

## Checks, in order

**Primary** (`src/ipc/act/primary.rs`):
1. `not_act`. A watch, a TV or a read-only kind is `not_act` for both verbs.
2. `host_unreachable`.
3. `egress_metadata` (a work host).
4. `not_accepted`.
5. Shape: ids, digests, nonce and a known answer, else `malformed`.
6. `bad_proof`.
7. Freshness.
8. Rate limits.

Dedupe is by action id, and **a refusal is final** for that action id.

**Satellite** (`src/ipc/act/executor.rs`), on its own record and clock:
1. Personal.
2. Shape.
3. Accepted (`not_accepted`, `revoked`).
4. The signature over this satellite's own host name, against the pinned key.
5. Dedupe.
6. Freshness.
7. Rate limits.
8. **`device_perri_gate`**, in order: personal → the switch on (`perri_off`) → Perri enabled here
   (`perri_unavailable`) → Perri's focus not sensitive in the raw registry (`focus_closed`) → the device accepted now,
   under the key the latest roster lists (`not_accepted`). It is `pub(crate)`; the auto-mode
   arm goes through it too.
9. A durable `received` record, fsynced, before the runner or the store is touched.

Then:
- **Start** calls `PerriRunner::start_detached(StartedBy::device(name))`. A preflight failure reaches the device as the
  run card's `failed`.
- **Decide** calls `DecisionStore::answer_from_device`, atomically under the store's lock, from the held record:
  - **Not open:**
    - answered by someone else → `answered_elsewhere`;
    - `stale` → `decision_stale`;
    - otherwise `not_open`.
  - **Signed too early:** signed more than 10 s before the decision's `offered_at_ms` → `clock_skew`. A re-offer has a
    new `offered_at_ms` and nonce.
  - **Changed:** the nonce differs, or `card_digest` ≠ the card this satellite would send now, or `review_digest` ≠
    job 1's digest of the held record → `decision_changed`.
  - **Not offered:** the answer is not in `device_answers` → `not_answerable`.
  - **Otherwise:** `leave` → `left`; a posting answer → `posting`, and the engine posts. The executor never builds a
    review: `review_for` does.

`device_answers` lists what a device may answer:
- nothing unless the decision is open;
- `["leave"]` when the decision is protected;
- otherwise job 1's offered answers, minus every answer whose review has text when `text_withheld` is set (a bare
  approval stays);
- `discuss` → `["leave"]`; `skip` → nothing.

## What leaves the Mac

| Data | Leaves? |
|---|---|
| PR repo, number, head, CI, changed lines, protected flag | In the card |
| Title (≤ 200), author (≤ 64) | In the card, redacted |
| Perri's reasoning (≤ 280) | In the card, redacted; never for a protected PR |
| Counts, recommendation, batch label, state, who answered | In the card |
| Run state, progress counts, who started it, failure code | In the card's `run`; never `stop_detail` |
| Draft body and inline comments (paths included) | Only in `perri_review_text`, to the one requesting Act device, when not withheld |
| The run's transcript, tool calls, prompts | Never |
| Anything from a protected repo beyond the closed facts | Never |

## The phone: the review card

The Perri tab shows one card per personal Mac that has sent a `perri_device_state`. `PerriReviewCardModel` decides
every word and the button; the view only draws it.

- **Precedence.** A work Mac says only that details stay on it. A Mac that is away is never shown as reviewing: its
  last frame is stale. Then queued, running, done, failed, no run. Every state has its time.
- **Start** is offered only on a Mac with no review under way, to an Act device it accepted, with the gate `open`.
  Otherwise the card says what is missing. The phone's own link being down is not the Mac being away: the card stays
  as it was, says "Last known", and Start is disabled.
- **The count.** With PRs waiting the card says how many, after an ended or failed run too. With none, a current card
  says "Nothing waiting" and has no Start. A card that is not current never says that.
- **One tap, one start.** Face ID only when no Act session is open; cancelling sends nothing. A start is never sent by
  a launch, a reconnect, a timer or in the background. A tap after "no answer" (30 s) sends the identical signed bytes
  while they are under 110 s old, so the Mac still runs it once; later, or after a refusal, a tap signs a new action.
- **After `run_started`** the card reads "Queued" until a frame accounts for that run (it names the run, or was made
  after the answer), so it never falls back to idle while the projection lags.
- Haptics are `PerriFeedback`'s: only the outcome of this phone's own tap.
- The projection is held in memory only, never in the content cache: it carries Perri's reasoning.

## The phone: her decisions

Under a Mac's review card the Perri tab lists its decisions: open ones oldest first, then what is being posted, then
what ended in the last 24 h. Left decisions and PRs she passed over are never listed. `PerriDecisionCardModel` decides
every word and button, `PerriAnswerStore` what an answer does; the views (`PerriDecisionCardView`, `PerriReviewSheet`)
only draw. No push notification exists for a decision, and nothing on the phone can merge.

Finished decisions (`posted`, `answered_on_github`, `stale`; `PerriDecisionFold`) sit below a Mac's other cards behind
a "Done (N)" row, closed until tapped and remembered while the app runs. A card with this phone's answer still
unresolved (sending, refused, expired) is not folded. Asking for a finished card (a notification, a Queue tab row)
opens the row and scrolls to it. Badges and counts are unchanged.

- **A button is enabled only when all of these hold.** (1) The device holds Act, the Mac accepted it and the gate is
  `open`. (2) The decision is `open`. (3) The digest the phone computes from the card it drew equals `card_digest`; if
  not, every button is off and the card says to answer on the Mac. (4) No answer of this phone's is on its way. (5) For
  an answer that posts text, that text was fetched, drawn, and its end was on screen for one second.
- **What is offered** is the card's `answers`, in order. Whatever the Mac listed, a protected PR and a Discuss decision
  offer only Leave, and withheld text is never posted.
- **Read to the end** is the approval card's `ReadToEndGate`, keyed by the digest of the text as drawn: a changed draft
  starts unread, and going to the background or a dialog over the text restarts the second. VoiceOver on the last line
  counts. If the end cannot be observed, the text is paged and the last page counts.
- **Face ID.** Approve and Request changes always ask, with a new `LAContext` that signs once, even inside an open Act
  session. Approving a PR she would request changes on is confirmed first. Leave uses the Act session.
- **What is signed** is computed on the phone: the card's digest and the review's digest (a bare approval for a batch,
  and for approving against her). After Face ID the card is looked up again; if it moved, nothing is signed.
- **One minute.** A signed answer goes out within 60 s of its signature, the same bytes each time, or never.
- **A batch** posts bare approvals. The card carries no result per PR, so a batch that ends `not_posted` says that not
  all were approved and to check on GitHub; it cannot say which.
- **The review text** is held in memory while its sheet is open: never on disk, never logged. What stays is its digest
  and whether its end was reached.
- **Needs you.** Each open decision is a row of the Queue tab, and the Queue badge counts the ones this phone could
  post an answer to, a batch once. The Perri tab's badge and the app icon's do not count them.
- **Haptics** (`PerriFeedback.DecisionMemory`): a decision that becomes answerable, once per id; and the outcome of
  this phone's own answer. Other devices' answers and auto posts are silent.

## Threat notes

- **The phone ↔ primary hop.** It is `wss://` pinned to the daemon's key once the phone is secured
  ([device-tls.md](device-tls.md)). Before that, or for an older app, it is plain `ws://` with a bearer token. Over
  plain `ws://`, a party reading LAN traffic can read cards and a fetched review text, as it can read transcripts
  today. It **cannot** forge an answer or a start: the satellite checks the Secure Enclave signature against the key
  its human pinned. Face ID per posting answer is enforced by the phone. The Mac cannot verify it beyond the
  key's `.userPresence` policy.
- **What the satellite trusts the primary for.** It trusts the primary's `device_id` only to decide whether to
  **send** a card or a review text (reads). Every action is verified by signature on the satellite.
- **The switch.** It lives in `config.toml`. A local agent with file access could edit it, but the edit takes effect
  only after a restart. The Settings switch is the person-only way to change it live.
- **A mis-tap.** An approval from the operator can satisfy a required team review, so a mis-tap can make a teammate's
  PR mergeable. The mitigations:
  - Face ID per posting answer;
  - read-to-end for text;
  - a second confirmation against her recommendation;
  - Device activity;
  - the undo (a Request changes from the Mac) before a merge.

## Install order

1. The daemon on the primary and on each personal Mac.
2. The Mac app on each personal Mac.
3. The iPhone and iPad app. Before the Macs are updated it shows no card, because no `perri_device_state` arrives.

With the switch **off**, nothing changes. An older app ignores the new frames. An older primary does not pass the
verbs on (the phone sees `host_unreachable` or `malformed`). An older satellite refuses the new verbs.
