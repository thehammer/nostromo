# W13 — Push notifications: closed-vocabulary push engine on the primary, a stateless AWS relay, and iOS registration

> **2026-12-13: superseded.** The relay was never deployed. The primary now sends to Apple directly (see `docs/push.md`); `infra/push-relay/` was removed and lives in git history.

## Refreshed 2026-11-24 against `origin/main` `4cafd5e8` (W9 as built; Perri's #522 review items)

Wins over the sections below where they differ.
- **Ordinals moved by one.** W9 shipped **eight** verbs, 98–105: the seven
  planned plus `DeviceSetAdmin` (105) (`src/ipc/peer.rs:2685-2692`), and
  `CLIENT_MSG_VARIANTS` is **106** (`:2582`, asserted `:2738-2739`). W10,
  W11, W12 and W15 add no `ClientMsg` variant. So the four push verbs take
  **106–109** (`RegisterPush` 106, `SetPushPrefs` 107, `PushSentLog` 108,
  `PushWaiting` 109), S7a's `OperatorPresence` takes **110**, and the
  constant goes **106 → 111**. Re-derive on the base if anything else landed
  a verb first. Below, "105–108" means 106–109, `OperatorPresence`'s
  "109" means 110, and the old constant "110" ("105 → 110") means 111.
- **There is no `paired_extra_allowed`.** W9's follow-up (#528) removed it.
  As built, a `Paired`-only verb is `Refused` in `network_policy`
  (`peer.rs:1207-1220`) and is handled **before** `handle_client_msg`, at the
  pre-dispatch site in `handle_client` (`src/ipc/server.rs:1379-1395`):
  `DeviceHub::dispatch` acts on `DeviceUnpairSelf` only for `(PeerTrust::Paired,
  Some(device_id))` (`src/ipc/device_hub.rs:259-266`, the device id from
  `PeerOrigin::ws_device`, `server.rs:445`) and returns `NotHandled`
  otherwise, so every other peer falls through to the FND-1 refusal. **Gate
  the push verbs the same way:** a `dispatch(&msg, trust, ws_device,
  conn_key, &targeted_tx)` on the push engine (`src/push/`), called at that
  same site next to the hub, that handles `RegisterPush`, `SetPushPrefs`,
  `PushSentLog` and `PushWaiting` only for `(PeerTrust::Paired,
  Some(device_id))`, scoped to that device id, and returns `NotHandled` for
  every other trust (including W10's `Satellite` and `Routed`). None goes into
  `NETWORK_ALLOWED` (`peer.rs:2552`). `OperatorPresence` is not a network
  verb at all: `Refused` in `network_policy`, and handled in
  `handle_client_msg` only when `trust == PeerTrust::OperatorApp` (ignored
  from `LocalOther`).
- **`RegisterPush` itself carries `capabilities`** (Perri, #522). Until now
  only the stored record had `capabilities`, with nothing on the wire to fill
  it. The verb is `ClientMsg::RegisterPush { apns_token, environment, tz,
  capabilities: PushCapabilities }`, with `#[serde(default)]` on
  `capabilities` (absent = every flag `false`) and `PushCapabilities {
  nse_withdraw: bool }` (`#[serde(default)]` per field). The record stores
  what the latest `RegisterPush` sent; W13's iOS side sends `nse_withdraw:
  false`. W16 adds `nse: bool` to the same struct (W16, "The extension must
  actually run").
- **The relay maps `mutable_content` to `aps.mutable-content`** (Perri,
  #522). W16's Notification Service Extension only runs for pushes with
  `"aps": { "mutable-content": 1 }`. The relay sets it when the request's
  `mutable_content` is `true` and omits it when `false`; a relay test asserts
  both from the APNs request body captured by `wiremock`. Criterion W13-37.
- **Where the presence field is stripped** (Perri, #522). Not in
  `redact_for_network` (`peer.rs:1391`) and not in `outbound` (`:1014`): W10's
  `personal` uplink sends through `peer::outbound(PeerTrust::Tcp, …)`, which
  calls `redact_for_network`, so stripping there would drop
  `operator_presence` from Sendai's own uplink and the primary would never see
  `away`. Strip it in `handle_client`'s per-connection write step instead,
  after `outbound`, for `PeerTrust::Paired` and `PeerTrust::Tcp`: the
  broadcast, targeted and replay paths (`server.rs:1181`, `:1230` and the
  replay `filter_map`s at `:1020-1150`), the way `without_notes_unless_model`
  (`:1233`, defined `:3988`) already trims the targeted path per connection.
  Tests: a `personal` satellite's `DecisionRequest` reaches the primary with
  `operator_presence` set, and a `Paired` (and a `Tcp`) peer on the primary
  receives the same frame without it. Criterion W13-38.

## Refreshed 2026-11-23 against `origin/main` `8f0328b9`

Versus the 2026-10-18 version (read the memo's "What changed since
2026-10-18"):
- **Ordinals.** The four push verbs take **105–108** after W9 (98–104, since
  Q2 removed two W9 verbs), not 50–53, and S7a's `OperatorPresence` takes
  **109** (added with the 2026-11-23 sign-offs below); `CLIENT_MSG_VARIANTS`
  105 → 110. Re-derive on
  the base.
- **MC4 is merged.** Kit's `NeedsYouAggregator` and `MotherNeedsYouProducer`
  exist (`Shared/NostromoKit/Sources/NostromoKit/NeedsYou/NeedsYou.swift:142`,
  `:186`); share the rules table with them as planned (the "if MC4 has not
  landed" fallback is dead).
- **Line references re-derived:** `MotherJob` `src/mother/mod.rs:174`
  (`crew_opt_in` `:262-270`); `DecisionRequest` `src/ipc/protocol.rs:3286`;
  `ApprovalPending` `:3367`; `PrQueueItem` `src/data/perri_queue.rs:105`;
  `PrDetail` `src/data/perri_queue_native.rs:244`, `get_pr_head_sha` `:1989`;
  the Perri queue still searches only `org:Carefeed`
  (`perri_queue_native.rs:1037-1038`), so S5 stands; `ask_decision`'s
  `no_operator` is `src/mcp/tools/ask_decision.rs:90`; the Mother poller is
  `run_mother_pollers` (`src/bin/nostromd.rs:864`, 2 s at `:931`); retained
  frames `src/ipc/server.rs:4483`.
- **New push sources stay out.** Authored-PR events (CI state, Perri verdicts,
  merge results) are `LocalOnly` and never reach the primary; tracker
  `TrackerSummary` counts reach it but are not a push kind in the PRD. No new
  push kind is added without Ada.
- **Relay gate.** After merge, add the `relay-test` gate (memo, crew delta 5).
- **Gates.** Rust, Python and Swift all run, one after another (Mother's
  code): measured ≈ 5 + 20 + 24 ≈ 49 min per pass (memo, "Estimate"), plus
  `relay-test` once crew delta 5 lands.

## Sign-offs folded in (2026-11-23: Ada's memo, the operator's decisions, the entitlement finding)

Ada signed off S1–S8 and the operator answered Q1–Q8 (memo, "Decision log
2026-11-23"). Ada is rewriting `docs/prds/push-relay.md` in parallel, so this
file cites decisions by id. **This section wins over any older text below.**
Nothing here waits on anyone; the relay's AWS account is needed only for the
operator's deploy step after merge.

- **S1, withdrawal: replace in place, from day one, as the v1 design.** The
  Apple filtering entitlement that silent removal needs was investigated on
  2026-11-23 and **will not be requested**: Apple's request form requires a
  published App Store app and one of four use cases (end-to-end encrypted
  messaging, earthquake warnings, education platforms retracting urgent
  alerts, healthcare-professional patient-care alerts), and Nostromo is
  neither published nor truthfully any of them (memo, decision log). So for
  every device, when an item that had its own notification leaves the waiting
  set, the publisher sends **one alert push with the same `collapse_id`**
  (the item's `item_ref`), `interruption_level: passive`, no sound, priority
  10, the corrected `badge`, title `Kind · host` and body `ref no longer
  needs you` (for example `Mother · kobe` / `Job 3f9a1c2e no longer needs
  you`), where the ref is `Job 3f9a1c2e`, `PR #4821`, or the
  decision's agent from the fixed set (`Claudia`, `A session`). The phrase
  *no longer needs you* joins `vocab.rs`. Items that never had their own
  notification (coalesced, held for quiet hours, kind off) get a badge-only
  push, as before. **No background push is ever sent to remove a
  notification in v1.** Ada's sign-off memo (S1) chose replace in place over
  best-effort removal, and the push PRD's v1 withdrawal is replace in place
  plus removal of delivered notifications when the app opens or comes to the
  foreground; silent removal is listed there only as a later, optional
  enhancement. The app removes stale notifications itself whenever it runs
  (foreground connect, launch). If the operator already dismissed the
  original, the replacement still arrives once, as a passive entry with the
  same collapse id (so the item never has two entries).
  - *APNs facts relied on (documented by Apple):* `apns-collapse-id` merges
    notifications with the same identifier into one for the user, and must be
    at most 64 bytes (`item_ref` is 16 hex characters); the passive
    interruption level adds a notification without lighting the screen or
    playing a sound; background (content-available) pushes are low priority,
    throttled, and not delivered to an app the user force-quit, which is why
    they are not the mechanism. *Unverified, checked on the device in
    W13-26:* that a passive replacement of a delivered active notification
    updates it in place without lighting the screen, and whether iOS moves it
    in the list. If the device check shows the screen lights, report it to
    Ada (her S1 sign-off asks for that evidence) rather than changing the
    design.
- **S2.** Decisions are never coalesced and never count toward the burst
  threshold (a Summary cannot carry a timeout). **S3.** Unknown PR size
  omits the size phrase. **S6.** *times out in under 1 min* below 60 s.
  Already in the plan; tests W13-3, W13-4, W13-13 keep them.
- **S5, extended by Ada's PRD to every kind.** A repository name appears in a
  notification of **any** kind only if the host is personal **and** the
  repository's owner is known and not a work owner; an unknown owner counts as
  a work owner. An item's owner is the owner of its repository's remote:
  - **Review:** the PR's `owner/repo` (`PrQueueItem`), always known.
  - **Mother job:** `MotherJob.repo` is a bare name (`src/mother/mod.rs:178`;
    the golden fixture has `"repo": "admin-portal"`), so Mother jobs **do not
    carry their owner**. The owner is taken from `pr_url`
    (`https://github.com/OWNER/REPO/pull/N`) when the job has one, else it is
    unknown, so no name is shown.
  - **Decision:** the originating daemon resolves the focus's project path's
    `origin` remote (`git -C <path> remote get-url origin`, parsed for a
    `github.com` owner; local only, no network) and stamps
    `DecisionRequest.repo_owner: Option<String>` beside the repo name; W10's
    metadata arm drops both. No remote or another host → unknown.
  `push.work_owners` (default `["Carefeed"]`) can only grow:
  the default cannot be removed, and additions are made only on the
  operator's machines (`nostromo push work-owner add <owner>` on the primary,
  or `config.toml`). `PushStatus` carries `work_owners` and the phone shows
  it read-only, like host classes. Today every review is a Carefeed PR, so no
  review shows a repository name. Criterion W13-32.
- **S7 / operator Q4.** The phone answers nothing in this sequence. A decision
  notification's only action is **Open**, to a read-only screen with "Answer
  it on your Mac". Already the plan (W13-19, W13-25).
- **S7a, when a decision pushes (built, with the "locked or idle" signal).**
  Ada's rule: push **at once** if the Mac presenting the decision is locked,
  asleep, or has had no operator input for 2 minutes; **otherwise push 30 s
  after it was raised if still unanswered**; a decision answered at the Mac
  within 30 s produces no push and a `skipped_resolved_in_grace` line
  ("skipped: resolved during grace delay" in the sent log). **It can be
  built:** the verified Mac app already observes lock, sleep and idle time
  (`macOS/Nostromo/UI/Mother/AuthoredPrsDemandReporter.swift`: the
  `com.apple.screenIsLocked`/`screenIsUnlocked` distributed notifications,
  `NSWorkspace` sleep and wake, and `CGEventSource.secondsSinceLastEventType`,
  which needs no extra permission and already runs on both Macs). W15 adds an
  `OperatorPresenceReporter` that sends `operator_presence` to the local
  daemon; this wedge adds the daemon side:
  - `ClientMsg::OperatorPresence { state: active | away }` (ordinal 110 as of 2026-11-24).
    Accepted only from `PeerTrust::OperatorApp`; ignored from `LocalOther`;
    `Refused` for every network trust (it is not in `NETWORK_ALLOWED`, and no
    `Paired` pre-dispatch hook handles it; 2026-11-24 section). No reply. `"presence"` is added to
    `Welcome.features` on every daemon.
  - The originating daemon keeps the latest state per operator-app
    connection (dropped on disconnect) and stamps
    `DecisionRequest.operator_presence: Option<Presence>`: `away` if every
    connected operator app that renders decisions reports `away`, `active` if
    any reports `active`, `None` if none has reported (an app older than W15).
    When the combined state changes to `away` while decisions are active, the
    daemon re-broadcasts each active `DecisionRequest` with the new value; the
    engine treats it as the same item (one notification per lifetime still
    holds) and sends at once if it has not sent yet.
  - W10's metadata arm for `DecisionRequest` keeps `operator_presence` (an
    enum, safe for `work`), and the satellite's personal-profile uplink keeps
    it too (an explicit exception, like `host`).
  - Engine: a decision is due at `raised` when `operator_presence == away`,
    else at `raised + decision_grace_secs` (default 30, config for tests). A
    decision resolved before it is due is skipped and logged.
  - This **replaces** the 2026-10-18 `local_operator` field: a decision only
    exists while a verified Mac app is connected (`ask_decision` fails fast
    with `no_operator` otherwise, `src/mcp/tools/ask_decision.rs:90`), so
    that field would always be true and no decision would ever push.
  - Privacy: presence leaves the satellite only as this field on an open
    decision, and only to the primary. The primary **strips** it from
    `DecisionRequest` before delivering the frame to any `Paired` or `Tcp`
    peer (in `handle_client`'s per-connection write step, never in
    `redact_for_network`; 2026-11-24 section), so phones never see it, and it is
    never in a relay request.
  - Sleep is best effort: a sleeping Mac's daemon sleeps too, so an `away`
    sent at sleep may never arrive; the 30-second rule covers it.
  - If W15 has not merged when this wedge runs, `operator_presence` is always
    `None` and the 30-second rule alone applies, which Ada accepted.
  Criterion W13-31 replaces the old W13-9 timing.
- **Operator Q5: what a work-host (Kobe) notification may say.** The
  operator's answer: kind, host, short ref and fixed reason. The per-kind
  fixed fields beyond that (a decision's agent from the fixed set, choice
  count and timeout; a review's size phrase and waiting count) are Ada's
  payload contract in the push PRD, covered by the operator's blanket
  acceptance of her recommendations, not part of his Q5 answer. Examples:
  `Mother · kobe` / `Job 3f9a1c2e asked a question`; `Decision · kobe` /
  `Claudia is waiting on you · 3 choices · times out in 4 min`; `Review ·
  kobe` / `PR #4821 · small change · 3 waiting`. W13-1 and W13-3 assert it.
- **Operator Q6: the relay's AWS account.** A **new dedicated personal AWS
  account, or a member account in the operator's personal AWS
  Organization**; never a Carefeed account, and not the operator's existing
  general-purpose personal account. The README's first step says so
  (criterion W13-27).
- **Attention items (Ada's call): count-only for all three** in v1
  (`progress_stalled`, `burn_ahead`, `gates_incomplete`): they count toward the
  badge and the next Summary and never push on their own.
- **Shared reason phrases.** W11 ships `tests/fixtures/push-vocab/
  reason_phrases.json` (the Mother reason table, used by the app's work-host
  rows, Q8). `vocab.rs` asserts its table equals that fixture, so the app and
  the lock screen say the same thing.
- **Operator Q3 / S8.** Work-host and PHI-repo notifications never carry extra
  detail on the phone; `PushDetail` is W16's and returns no text for them.
  The settings screen lists each work host with "Details stay on" and its
  name ("Details stay on kobe").

## Refreshed 2026-10-18 against `origin/main` `d61c62d` (history)

Read `docs/plans/backplane-sequencing.md` first ("What changed", bets B9
and B10, "Wire inventory", "Install coordination") and the push PRD's
design-loop notes **turn 2** (S7, S8). Versus the 2026-10-10 draft:
- **Withdrawn (S7, B10):** `ClientMsg::DecisionAnswer.host`, the
  `push_available` input to `has_operator_for`/`ask_decision`, and
  `ServerMsg::PushAvailability` (PRD clarification C3). Decisions and
  approvals are answered only by the verified Mac app; a phone that can
  receive a push is not an operator. `ask_decision` behaviour is unchanged.
  A decision notification is still sent (it tells the operator to go to the
  Mac); its only action is Open.
- **Satellite data is B9-filtered.** A `work` satellite (Kobe) sends
  metadata-only `MotherJobs`, `DecisionRequest` and `PerriState`
  (W10's `redact_for_uplink_metadata`). This wedge must build every
  notification from those metadata fields alone, which the closed
  vocabulary already requires. The satellite maps `agent` to the fixed set
  (*Mother / Perri / Fred / Teri / Claudia / A session*) **before** egress, so
  a raw agent name never leaves Kobe.
- **Mother crew fields already exist** (MC1): `MotherJob.activity`
  (`src/mother/mod.rs:223`), `decision`, `attention`/`attention_reasons`,
  and the helpers `is_awaiting` (`:280`), `open_decision` (`:295`),
  `unacked_attention` (`:301`), `is_held_for_operator` (`:308`). Only
  `paused_at` is new. Reason phrases map from `paused_reason`, `activity`
  (`gate_hold`, `review_hold`, `adherence_blocked`, `operator_hold`,
  `pipeline_blocked`) and attention reasons (`progress_stalled`,
  `burn_ahead`, `gates_incomplete`, `decision_awaiting`); unknown → *needs
  you*. **Do not invent a second "needs you" heuristic.** The rules are the
  ones MC4 gives its Kit `MotherNeedsYouProducer`
  (`.claude/plans/mother-crew-client-mc4-needs-you-and-notifications.md`),
  which MC4 builds in Kit so iOS can reuse it later: one item per awaiting or
  held job, plus one per **unacked** attention reason other than
  `decision_awaiting` (the hold item already covers that one). The daemon
  mirrors them with the `MotherJob` helpers above, and a shared fixture table
  (below) keeps Rust and Kit from drifting. Acknowledgement semantics are in
  "Acknowledgement and withdrawal".
- No `PROTOCOL_VERSION` bump; the primary advertises `"push"`. New
  `ClientMsg` ordinals per the memo's wire inventory (106–109 since 2026-11-24), `Paired`-only
  and self-scoped.
- Tests run in CI: Rust (daemon and the `infra/push-relay` crate) in the RWX
  sandbox, Kit/iOS on GitHub Actions. Hermetic: `wiremock` stands in for the
  relay and APNs; no AWS, no APNs, no network.
- Edits the iOS Xcode project and the session wire: obey the memo's
  dispatch exclusions. If the operator chooses to split this wedge (memo
  open question 8), W13a is everything except "iOS app", W13b is "iOS app".

## Context

After W9–W12, a phone sees the primary daemon's state whenever the app is
open and the VPN is up. When iOS suspends the app (commute, meeting), the
operator does not learn that a Mother job is waiting on an answer, that an
agent session raised a decision (default timeout 5 min,
`src/mcp/tools/ask_decision.rs:37`), or that a PR entered their review queue.
The only way to reach a suspended app is Apple Push (APNs). APNs needs a
provider holding a `.p8` signing key, so this wedge adds a small relay in a
**dedicated personal AWS account** (a new account, or a member account in the
operator's personal AWS Organization; never Carefeed's; operator Q6). Bet B2 in
`docs/plans/backplane-sequencing.md` keeps the data plane on WireGuard; the
relay carries only notification text.

The product contract is `docs/prds/push-relay.md` (Ada's PRD). Read the whole
file, including **"Design-loop notes for Ada"** at the end: it records the
operator's answers to the two open questions, sign-offs S1–S8, and
clarifications C1–C8 that this plan implements. In short:

- Every notification is built only from a **closed vocabulary**: kind, host
  name, a short reference, and fixed phrases and numbers that Nostromo
  generates. **No worker-, agent-, person- or GitHub-authored text ever goes
  to the relay.** Repository names appear only for hosts the operator
  classified as **personal**; unclassified means **work**.
- Three kinds (Mother awaiting, decision request, PR review requested) plus a
  **Summary**. Summaries come from burst coalescing, the 07:00 digest at the
  end of quiet hours, and an **evening summary at 17:30** (operator answer to
  open question 1; configurable per device).
- A **2-minute grace delay** for Mother and review items (skipped if
  resolved). Decisions push at once when their Mac is away, otherwise 30 s
  after being raised if still unanswered (S7a). Also: quiet hours
  (default 22:00–07:00, phone-local), per-kind switches per device, and one
  notification per item over its lifetime.
- **Withdrawal** of a resolved item's notification (replaced in place with
  `<ref> no longer needs you`, S1), the badge kept equal to the number of
  waiting items, and expiry (decision deadline, else 4 h).
- A **Sent notifications** log kept on the operator's machines for 7 days, and
  a "not delivered since" banner.
- The relay keeps only `{time, kind, outcome, anonymous device ref}` for
  7 days.

On-phone enrichment and the Notification Service Extension are **W16**
(`docs/plans/backplane/W16-ios-push-enrichment.md`), which depends on this
wedge; lock-screen decision actions are withdrawn (S7). This wedge delivers
working, contract-text notifications end to end, including the v1
withdrawal mechanism (replace in place through the collapse id, S1).

Where things live:

- **Primary** (Tokyo, `mode = primary`, W10): runs the push engine. It sees
  every host's frames: local ones on its broadcast channel, and satellite
  ones arriving host-tagged over the uplink.
- **Satellites** (Kobe, Sendai): send nothing to the relay. They only stamp
  facts the primary needs onto frames they already publish.

## Target
- **Repo:** nostromo (daemon and iOS) plus a new `infra/push-relay/` crate in
  the same repo
- **Branch:** `feat/backplane-push-relay`
- **Base:** `origin/main` (W12 merged; W9–W11 are therefore merged too)
- **Max cost:** $80 (expected ≈ $32; see the memo's Estimate; raised from $75
  on 2026-11-23 for S7a's presence verb and the replace-in-place withdrawal)

## Files to change

Daemon wire and data (additive; every new field is `#[serde(default)]` and
skipped when `None`, so W9–W12 fixtures still decode):

- `src/ipc/protocol.rs:3286-3296` (`ServerMsg::DecisionRequest`). Add these
  fields (plus `repo` and `repo_owner` for S5, above):
  - `deadline: Option<DateTime<Utc>>`.
  - `agent_class: Option<AgentClass>`: the session's agent mapped to the
    fixed set (`mother | perri | fred | teri | claudia | other`) on the
    originating daemon. The raw agent name is never put on the wire.
  - `operator_presence: Option<Presence>` (`active | away`): S7a, replacing
    the 2026-10-18 `local_operator: bool` (see "Sign-offs folded in").
  `DecisionResolved` and `PerriState` already gain `host` in W10. There is
  **no** `host` on `DecisionAnswer` (B10).
- `src/ipc/decisions.rs` (`DecisionRegistry::submit`). Take `deadline` and
  `agent_class`, put them on the `DecisionRequest`, and set
  `operator_presence` from the presence table at broadcast/promotion time
  (re-broadcast on a change to `away`; S7a). `has_operator_for` is at
  `:393`.
  `src/mcp/tools/ask_decision.rs` computes `deadline = now + timeout_secs`
  before `submit` and maps the tag's `agent_name` (through
  `SessionManager`, `src/ipc/session_manager/mod.rs`) to `AgentClass`.
  **Do not change** `has_operator_for`, the operator registry, or the
  `no_operator` fail-fast in `ask_decision` (B10; AP1).
- `src/mother/mod.rs:170-250` (`MotherJob`). Add only
  `#[serde(default)] paused_at: Option<DateTime<Utc>>` (verify it is in
  `mother list --format json` and in the vendored contract fixtures; if it
  is not, use first-seen time and skip the field). Leave the tolerant decode
  (`src/mother/decode.rs`) and the crew types alone; extend the golden
  fixtures only if the new field appears in Mother's output.
- `src/data/perri_queue_native.rs:228-235` (`PrDetail`). Deserialise
  `additions` and `deletions` (`#[serde(default)] Option<u64>`). Then:
  - `GetPrHeadResult::Open` (`:243`, built at `:1928`) carries
    `changed_lines: Option<u64>` (additions + deletions).
  - `ci_state_cached` (`:1709-1742`) returns it alongside the SHA, and the
    bucket-1/2 fold at `:1108-1113` and `:1259-1262` stores it on `Candidate`
    (`:357-381`, new `changed_lines: Option<u64>`).
  - `classify`/`render_items` (`:477-563`) copy it to `PrQueueItem`
    (`src/data/perri_queue.rs:105-131`, new
    `#[serde(default, skip_serializing_if = "Option::is_none")]
    changed_lines: Option<u64>`).
  - In `src/data/perri_queue_targeted.rs`, add `additions deletions` to the
    GraphQL probe query (`:840-880`), carry them on `ProbedPr` (`:791`), and
    write them in `upsert_from_probe`.
  - No new GitHub requests. The queue tests that count requests must stay
    unchanged.
- `src/config.rs:51-136` (`Config`). Add a `push: Option<PushConfig>` table,
  read **on the primary only**:
  - `relay_url`.
  - `relay_token_path` (default `~/.nostromo/push-relay-token`).
  - `enabled` (default `true`).
  - `hosts: BTreeMap<String, HostClass>` with `HostClass ∈ { work, personal }`.
    An absent host is `work`.
  - `work_owners: Vec<String>` (default `["Carefeed"]`, which cannot be
    removed; the list only grows; PRD S5).
  - `decision_grace_secs` (default 30; S7a).
  - `grace_secs` (default 120; tests only).
  The key is `push.relay_url`, not top-level `relay_url`: `Config.relay_url`
  (`:105`) is the GitHub relay.

Daemon push engine (new module):

- `src/push/mod.rs`: `PushEngine::spawn(config, server)`. It is primary-only
  and is a no-op without `[push]`. It subscribes to the broadcast channel,
  and it also reconciles every 30 s against the retained-frame cache
  (`retain_broadcasts`, `src/ipc/server.rs:4483`) so that a lagged receiver or
  a W12 `Gap` cannot strand an item.
- `src/push/items.rs`: the **item model**. `ItemKey` is one of:
  - `Mother{host, job_id}`
  - `Decision{host, request_id}`
  - `Review{host, repo, number}`
  Each item also carries an opaque random `item_ref` (16 hex chars) that is
  the only identifier sent to the relay. Items are derived from snapshots, not
  only from events:
  - **Mother:** the MC4 `MotherNeedsYouProducer` rules, mirrored here:
    - *Hold item* `Mother{host, job_id}`: `is_awaiting()` or
      `is_held_for_operator()`, and `paused_reason` not starting with
      `quota_`. It leaves the waiting set only when the job leaves
      `awaiting` or its decision resolves (an answer at the Mac). Acking
      `decision_awaiting` does not remove it (same as MC4).
    - *Attention item* `MotherAttention{host, job_id, reason, since}` for each
      entry of `unacked_attention()` whose reason is `progress_stalled`,
      `burn_ahead` or `gates_incomplete`. It leaves the set when the entry
      disappears, or when Mother reports it `acked: true`. A reason that
      lapses and returns carries a new `since`, so it is a new item.
    - Attention items are **count-only** for all three reasons (Ada's
      decision, 2026-11-23): they count toward the badge and the next Summary
      and never push individually (criterion W13-34).
    - Works on both full and
    metadata-shaped `MotherJobs` (W10 keeps state, `paused_reason`,
    `activity`, `paused_at`, attention reasons and the 8-hex id suffix).
  - **Decision:** active `DecisionRequest` until `DecisionResolved` arrives or
    `deadline` passes.
  - **Review:** present in the PerriState queue with `bucket == "requested"`
    (PRD clarification C2). A PR seen on two hosts is one item, keeping the
    first host.
  The "waiting set" drives the badge, withdrawal and summaries.
- `src/push/vocab.rs`: **every** fixed phrase as a `const`, plus the
  renderers that produce `{title, body}` per kind from typed inputs only.
  Free-text fields (`question`, `prompt`, `title`, `author`, …) are not
  parameters of any renderer.
  - **Mother reasons:** map `paused_reason`/`activity` to the PRD's phrases:
    - `user` → *asked a question*
    - `adherence_blocked` → *blocked after review*
    - `operator_hold` → *held after a failure*
    - `cost_cap` → *paused at its spend cap*
    - `activity == pipeline_blocked` → *pipeline blocked*
    - anything else → *needs you*
  - **Agent set:** render `agent_class` as *Mother / Perri / Fred / Teri /
    Claudia*, `other` or absent as *A session*.
  - **Decision timeout:** minutes rounded down; *times out in under 1 min*
    when below 60 s (S6).
  - **Review size:** `< 50` → small, `≤ 400` → medium, `> 400` → large. The
    size phrase is omitted when unknown (S3).
  - **Job ref:** the 8-hex suffix of Mother's id
    (`YYYYMMDDTHHMMSSZ-xxxxxxxx`, `~/Code/mother/plugins/mother/bin/mother:74-80`),
    validated `^[0-9a-f]{8}$`. If it does not validate, the body becomes
    `A job <reason>`.
  - **Host label:** must match `^[a-z][a-z0-9-]{0,15}$`, else the literal
    `host` (C6).
  - **Repository name (every kind):** only when `hosts[host] == personal`
    **and** the item's owner is known and ∉ `work_owners` (unknown = work;
    owner sources in "Sign-offs folded in", S5), rendered as the bare repo
    name without the owner, and must match `^[A-Za-z0-9._-]{1,40}$`, else
    omitted.
  - **`conforms(text, &VocabContext) -> Result<(), Offending>`:** the
    allow-list grammar checker the tests use.
- `src/push/schedule.rs`: a pure state machine driven by an injected clock
  (`now` passed in; no `Instant::now()` inside) so tests run on paused time.
  - **Grace delay:** `due = start + grace_secs`, where `start` is Mother's
    `paused_at` or first-seen time, and a review's first-seen-in-`requested`
    time (C1). Decisions follow S7a: due at `raised` when
    `operator_presence == away`, else at `raised + decision_grace_secs`.
  - **Skip-if-resolved:** logs `skipped_resolved_in_grace`.
  - **Coalescing with exact lookahead (S2):** when a grace-delayed item comes
    due, count pending unresolved grace-delayed items due in `[now, now+120 s)`
    for that device. If the count is ≥ 4, send one Summary covering them and
    mark them `coalesced` (they never push individually). Decisions are
    excluded.
  - **Per-device quiet hours:** IANA tz from the device; use `chrono-tz`, add
    to `Cargo.toml`. During quiet hours items are logged `held_quiet_hours`
    and never pushed individually.
  - **Morning summary** at quiet-hours end, and **evening summary** at
    `evening_summary` (default 17:30; skipped if inside quiet hours; `None`
    disables). Each is sent iff ≥ 1 enabled item is still waiting. The morning
    one fires at the configured end time even when quiet hours are off.
  - **Per-kind switches:** a disabled kind produces nothing and is excluded
    from summaries and from that device's badge.
  - **One notification per item lifetime.** A Mother job that leaves
    `awaiting` and re-enters is a new item.
- `src/push/devices.rs`: per-device push registration, stored on the primary
  in `~/.nostromo/push/devices.json` via atomic write (tmp + rename), keyed by
  the W9 device id. Each record holds:
  - `apns_token` and `environment` (`sandbox|production`).
  - `push_id`: random 128-bit, the relay's *anonymous device reference*.
  - `capabilities { nse_withdraw: bool }`: from the latest `RegisterPush`
    (which carries it, 2026-11-24 section); always `false` from W13's iOS side
    (W16 keeps it only for an optional later Filtering build).
  - `prefs { kinds: {mother, decision, review}: bool, quiet: Option<{start,
    end}>, evening_summary: Option<HH:MM>, tz: String }`.
  Before every send, check the W9 device registry. A revoked or unknown device
  is dropped and its push record deleted, so nothing is sent after revocation.
- `src/push/publisher.rs`: `POST {relay_url}/push` with `Authorization: Bearer
  <token>` via `reqwest` (`Cargo.toml:88`), 5 s timeout, **no retry and no
  queue**. Body (serde, `deny_unknown_fields` mirrored in the relay):
  `{push_id, apns_token, environment, push_type: alert,
  priority: 5|10, expiration_unix, collapse_id: item_ref, thread_id: host
  label, interruption_level: active|time-sensitive|passive, title?, body?,
  badge, mutable_content: bool, data: {item, kind, host, ref, resolved?:
  bool}}`.
  - `thread_id` = host label groups the lock screen by host.
  - Decisions use `time-sensitive`; Mother and review use `active`.
  - Expiration: the decision deadline, else now + 4 h.
  - Withdrawal (S1, every device): for an item that had its own
    notification, one alert push with the same `collapse_id`, `passive`, no
    sound, title `<Kind> · <host>`, body `<ref> no longer needs you`,
    `badge`, `data.resolved: true`; for an item that never had one, a
    badge-only push (`badge`, no title/body/sound, priority 5). No background
    push. `capabilities.nse_withdraw` stays in the record, always `false`
    (see W16: the filtering entitlement is not being requested).
  The relay's response, `{apns_status, apns_reason}`, determines the outcome
  logged.
- `src/push/sent_log.rs`: an append-only `~/.nostromo/push/sent.jsonl` on the
  primary. Each line: `{ts, push_id, kind, host, title, body, outcome}`, where
  outcome ∈ `delivered_to_apple | rejected_by_apple | relay_unreachable |
  held_quiet_hours | coalesced | withdrawn | skipped_resolved_in_grace`.
  Entries older than 7 days are pruned on every append and hourly. Also
  tracks per-device `last_ok_at` and `failing_since` for the banner.
- `src/ipc/protocol.rs` (new messages; `"push"` added to `Welcome.features`):
  - `ClientMsg::RegisterPush { apns_token, environment, tz, capabilities }`
    (`capabilities: PushCapabilities`, `#[serde(default)]`).
  - `ClientMsg::SetPushPrefs { prefs }`.
  - `ClientMsg::PushSentLog` → `ServerMsg::PushSentLog { entries }`, for this
    device only.
  - `ClientMsg::PushWaiting` → `ServerMsg::PushWaiting { items: [{item_ref,
    kind, host, ref}], badge }`: the reconcile-on-open answer.
  - `ServerMsg::PushStatus { prefs, host_classes, work_owners, last_ok_at,
    failing_since }`: targeted reply to the device. Host classes and work
    owners are **read-only**; there is no `ClientMsg` that changes them (S5).
  - A network peer may only read or write its *own* device's push record.
  - `ClientMsg::OperatorPresence { state }` (ordinal 110, `OperatorApp`
    only; S7a). `"presence"` added to `Welcome.features`.
  - FND-1: the four push `ClientMsg`s take ordinals 106–109 (or the next free
    ones; bump `CLIENT_MSG_VARIANTS` 106 → 111 with `OperatorPresence` at 110) and are `Refused` in `network_policy`
    and handled for `Paired` peers only by the push engine's pre-dispatch
    hook beside `DeviceHub::dispatch` (`server.rs:1379-1395`; 2026-11-24
    section); the
    three new `ServerMsg`s are `Open` and only ever sent targeted.
- `src/bin/nostromd.rs:196-260`: in `Primary` mode with `[push]`, call
  `PushEngine::spawn`.
- `src/bin/nostromo_cli.rs` (the `nostromo` CLI from W9): add `nostromo
  push host <name> work|personal`, which edits `[push.hosts]` in the primary's `config.toml`
  (the engine re-reads `[push.hosts]` on each render, so no restart and no
  new reload message is needed). Also `nostromo push work-owner add
  <owner>` (S5; there is no remove for the default), and
  `nostromo push status`: devices with prefs, last delivery, and the relay
  URL, but never tokens. Classification can only be changed from a shell on
  the primary.

Relay (`infra/push-relay/`, new standalone Rust crate, **not** a workspace
member; build with `cargo lambda`):

- `src/main.rs`: an AWS Lambda behind a function URL. It exposes two
  endpoints:
  - `POST /push`: requires the daemon bearer; the body is the schema above
    with `deny_unknown_fields`, `title` ≤ 64 and `body` ≤ 96 UTF-8 chars,
    `data` keys exactly the listed ones. It sends to APNs over HTTP/2 with an
    ES256 provider JWT (`jsonwebtoken`), the `.p8` read from Secrets Manager
    and cached ≤ 50 min. It sets `apns-push-type`, `apns-priority`,
    `apns-expiration`, `apns-collapse-id` and `apns-topic`, and returns
    `{apns_status, apns_reason}`.
  - `GET /records`: requires the daemon bearer; returns that `push_id`'s
    delivery records, filtered to `ts > now − 7 d` on read.
  The relay stores **no** device registry and **no** title, body, host, ref or
  repo. It writes one DynamoDB item per attempt: `{push_id, ts, kind, outcome,
  expires_at = ts + 7 d}`, with TTL on `expires_at`. Because TTL deletion is
  lazy, the read-time filter is what enforces "no record older than 7 days".
  `kind` ∈ `mother|decision|review|summary|withdraw|badge`.
  The handler logs only `kind`, a 6-hex prefix of `push_id`, and the APNs
  status.
- A safety ceiling of 60 pushes per `push_id` per 10 min (a DynamoDB counter
  with TTL). Product-level rate shaping is the daemon's job.
- `template.yaml`: SAM template defining:
  - the function and its URL (auth NONE; bearer checked in code);
  - the DynamoDB table with TTL;
  - the two Secrets Manager secrets (APNs key + key id + team id + topic;
    daemon token);
  - the log group with `RetentionInDays: 7`.
- `README.md`: everything needed to deploy from zero:
  - create the APNs auth key;
  - create the two secrets;
  - `sam build && sam deploy --guided`;
  - write the function URL into `[push] relay_url` and the token into
    `~/.nostromo/push-relay-token` on the primary;
  - rotate the daemon token without redeploy (update the secret; the handler
    re-reads it at most every 5 min).
  It also includes the PRD's privacy note verbatim. A short "host names"
  section says: set `host_name` explicitly in each satellite's `config.toml`,
  because the default comes from the OS hostname, which an MDM may set (C6).
- `tests/handler.rs`: run against an APNs stub (`wiremock`). Cover: bearer
  required; unknown body field → 400; over-long title → 400; record written
  with exactly `{push_id, ts, kind, outcome, expires_at}`; records older than
  7 d are not returned even if present in the table (use an in-memory store
  trait); headers mapped correctly.

iOS app (contract-text notifications, no extension; W16 adds the extension):

- `iOS/Nostromo/NostromoApp.swift`: add an `@UIApplicationDelegateAdaptor`
  `PushAppDelegate`. It does four things:
  - Calls `registerForRemoteNotifications` after the operator enables
    notifications (on the notification settings screen; `UNAuthorizationOptions
    [.alert, .badge, .sound, .timeSensitive]`).
  - On a token, sends `RegisterPush` over the W11 `WebSocketClient` whenever
    connected.
  - (No background-push removal handler: the push PRD's v1 withdrawal is
    replace in place plus removal when the app runs. Stale notifications are replaced through the collapse id,
    and removed by the app itself on launch and foreground connect.)
  - In the `UNUserNotificationCenterDelegate` tap handler, routes to the item.
- `iOS/Nostromo/Views/PushItemView.swift` (new): the tap target. It resolves
  `item_ref` via `PushWaiting` over the VPN and shows the Mother job, the
  decision (read-only, with "Answer it on your Mac") or the Perri PR. When unreachable, it shows kind, host and ref from
  `userInfo` plus "Your machines are unreachable" (W11's `.unreachable`
  state). It is never empty.
- `iOS/Nostromo/Views/NotificationSettingsView.swift` (new). Contents:
  - per-kind toggles;
  - quiet hours start/end with an off switch;
  - evening summary time with an off switch;
  - host classes shown read-only;
  - a link to iOS Settings when authorization is denied;
  - the "Show Previews: When Unlocked" recommendation (one sentence; W16
    shows it next to its personal-host enrichment toggles; work hosts read
    "Details stay on" plus the host name, with no toggle, operator Q3);
  - work owners shown read-only (S5);
  - the "Sent notifications" entry.
- `iOS/Nostromo/Views/SentNotificationsView.swift` (new): lists
  `PushSentLog`.
- A banner in the root view: when `PushStatus.failing_since` is older than
  15 min, show `Notifications haven't been delivered since <h:mm a>`.
- On every foreground connect: request `PushWaiting`, remove delivered
  notifications whose item is not in it, set
  `UNUserNotificationCenter.setBadgeCount(badge)`, and do this before the
  first screen accepts input (gate the root view's hit-testing on the first
  reconcile or a 2 s timeout).
- `Shared/NostromoKit/Sources/NostromoKit/Wire/`: Codable types for the new
  messages. `Shared/NostromoKit/Sources/NostromoKit/Push/PushPayload.swift`
  (new) parses `userInfo` into `{item, kind, host, ref}` and is shared with
  W16's extension.
- `iOS/Nostromo/Nostromo.entitlements` (new; referenced from
  `iOS/Nostromo.xcodeproj/project.pbxproj` target `Nostromo`, `:155-176`):
  `aps-environment` and
  `com.apple.developer.usernotifications.time-sensitive`.
  `iOS/Nostromo/Info.plist`: `UIBackgroundModes = [remote-notification]`.

Tests:

- `tests/push_vocab.rs` (new). For every kind × host class × Mother reason ×
  timeout/no-timeout × size bucket:
  - Feed inputs whose free-text fields (question, title, plan_path, branch,
    repo for work hosts, prompt, detail, choice labels and details, session
    name, PR title, author, owner, labels) each contain a unique marker.
  - Serialise the **entire relay request body**. Assert that no marker
    appears anywhere in it.
  - Assert `vocab::conforms` accepts title and body. Assert `conforms`
    *rejects* each marker when injected, which proves it is an allow-list.
  - Assert the exact title/body strings from the PRD examples.
  - Assert an unclassified host renders like a work host.
  - Assert a quota pause produces no item.
- `tests/push_schedule.rs` (new; pure, injected clock):
  - Grace send at 120 s, never before.
  - Resolved at 119 s → no send and a `skipped_resolved_in_grace` log line.
  - A decision with `operator_presence: away` is sent at t+0; with `active`
    or `None` at t+30 s; resolved at t+29 s → no send and a
    `skipped_resolved_in_grace` line; a re-broadcast to `away` at t+10 s →
    sent at t+10 s, once.
  - 4 grace items due within 120 s → exactly one Summary and no individual
    sends.
  - 3 grace items → 3 sends.
  - A decision during a burst → sent individually.
  - Quiet hours across midnight in `America/Chicago`, including a DST
    transition day: nothing during; one Summary at the end iff something is
    still waiting; none if all resolved overnight.
  - Evening summary at 17:30 iff waiting; skipped when inside quiet hours.
  - A disabled kind is absent from sends, summaries and the badge.
  - An item is never sent twice.
  - A re-entered Mother job is a new item.
  - A decision deadline passing → the replacement push and expiry.
- `tests/push_engine.rs` (new; in-process `Server`, `wiremock` relay). Cover:
  - Satellite-tagged `MotherJobs` with an awaiting job → one relay POST at
    grace end with `thread_id` = host.
  - The job leaving `awaiting` after send → exactly one replacement POST
    with the same `collapse_id`, `passive`, body `Job <ref> no longer needs
    you` and the decremented badge, and no background push.
  - Relay 500 or timeout → a `relay_unreachable` log line, no retry, and
    `failing_since` set.
  - A revoked device → no POST.
  - Each `PushSentLog` request returns only the requesting device's entries,
    and none older than 7 days.
- Additions to `src/data/perri_queue_native.rs`'s existing tests:
  `changed_lines` populated from the mocked `/pulls/{n}` body
  (`mount_pr_mocks`, `:2573-2657`, gains `additions`/`deletions`); the
  request-count assertions are unchanged.
- Additions to `src/ipc/decisions.rs` tests: `deadline`/`agent_class`/
  `operator_presence` on the broadcast (none reported → `None`; one app
  `away` → `away`; one `away` and one `active` → `active`; a change to
  `away` re-broadcasts active decisions); `OperatorPresence` from a
  `LocalOther` or network peer changes nothing; `has_operator_for`
  unchanged (a registered push device does not make it true).
- `tests/push_items.rs` (new): a table of golden Mother jobs (awaiting;
  held with an open decision; `gates_incomplete` unacked and acked;
  `progress_stalled` acked then re-raised with a new `since`; `quota_*`
  pause; work-send) mapped to expected items. The same table is vendored
  under `tests/fixtures/` for MC4's Kit producer test, so one change updates
  both; if MC4 has not landed, ship the table and note it in the PR.
- A B9 test in `tests/push_engine.rs`: a `work` satellite's metadata-only
  `MotherJobs`, `DecisionRequest` and `PerriState` produce the same
  notifications as full frames would for a work host.
- `Shared/NostromoKit/Tests/NostromoKitTests/PushPayloadTests.swift` (new):
  payload parsing; tolerates unknown keys.

## Approach

1. **Wire and data first.** Add the new fields (`DecisionRequest`
   `deadline`/`agent_class`/`operator_presence`, `MotherJob.paused_at`,
   `changed_lines`) with defaults. Run the Rust suite in the RWX sandbox and
   `make ci-remote ONLY=kit` before any behaviour change.
2. **`vocab.rs` and its tests (TDD).** This is the privacy boundary. Write the
   marker/allow-list tests first, then the renderers.
3. **`schedule.rs` as a pure state machine** with an injected clock: grace,
   lookahead coalescing, quiet hours, summaries, per-kind switches, the
   one-per-lifetime rule.
4. **`items.rs` derivation** from snapshots and events, plus the 30 s
   retained-cache reconcile.
5. **Devices, prefs and the publisher.** Add the `ClientMsg`/`ServerMsg`
   handlers and the sent log.
6. **Relay crate:** handler, SAM template and README. Unit tests against the
   APNs stub. Deploying is an operator step listed in the README. **Do not
   deploy from the job.**
7. **iOS:** registration, settings, sent log, banner, tap routing,
   reconcile-on-open, entitlements.
8. **CLI:** `nostromo push host` and `nostromo push status`.
9. Run the full suite in CI: the RWX sandbox for `cargo test`, clippy and
   `cargo test --manifest-path infra/push-relay/Cargo.toml` (add that crate
   to `.rwx/sandbox.yml` if the sandbox does not pick it up), and GitHub
   Actions for Kit and iOS (`make ci-remote ONLY=kit`, `ONLY=ios`). No local
   `cargo`, `swift` or `xcodebuild`.

## Acceptance criteria

Payload contract (tests):

- [ ] **W13-1** `tests/push_vocab.rs` passes. For a work-host Mother job with marker strings
  in question, title, plan, branch and repo, the full relay request body
  contains none of them, and title/body are exactly `Mother · kobe` /
  `Job 3f9a1c2e asked a question`. A personal-host Mother job shows
  `Mother · sendai · bishop` only when its owner is known (from `pr_url`) and
  not a work owner; with a bare repo name and no `pr_url` it shows `Mother ·
  sendai` (owner unknown = work). An unclassified host is identical to work.
- [ ] **W13-2** Each Mother reason maps to its phrase. An unknown reason gives *needs you*.
  A `quota_*` pause produces no item.
- [ ] **W13-3** A decision with markers in prompt, detail, choice labels and details, and
  session name produces a body naming the agent from the fixed set (or *A
  session*), the choice count, and the minutes left rounded down (*under 1
  min* below 60 s). There is no timeout phrase when `deadline` is `None`.
- [ ] **W13-4** A review renders `PR #<n> · <size> · <k> waiting`, with 49 → small,
  50 → medium, 400 → medium, 401 → large, and the size omitted when
  `changed_lines` is `None`. The repo appears only for a personal host whose
  owner is known and not in `work_owners`; the same owner rule is asserted
  for Mother and decision items.
- [ ] **W13-5** A Summary never contains a repository name.
- [ ] **W13-6** `vocab::conforms` accepts every rendered string and rejects any string
  containing a token outside the vocabulary. The test asserts rejection, not
  just acceptance.
- [ ] **W13-7** No `ClientMsg` can change host classification. A test sends every push
  `ClientMsg` from a network peer and asserts `[push.hosts]` is unchanged.

Lifecycle and frequency (tests with paused time and a wiremock relay):

- [ ] **W13-8** A Mother or review item is POSTed to the relay between 120 s and 122 s
  after its start. An item resolved before 120 s is never POSTed and logs
  `skipped_resolved_in_grace`.
- [ ] **W13-9** A decision is never coalesced and never counts toward the burst
  threshold (S2); its timing is W13-31.
- [ ] **W13-10** Every POST carries `thread_id` = host label, the correct
  `interruption_level` (decision `time-sensitive`, others `active`), and
  `expiration_unix` = the decision deadline or send time + 4 h.
- [ ] **W13-11** When an item leaves the waiting set, the device receives its
  withdrawal within 2 s of the primary seeing the change: for an item that
  had a notification, one passive alert push with the same `collapse_id`,
  `<Kind> · <host>` / `<ref> no longer needs you` and the new badge; for one
  that did not, a badge-only push. No background push is sent (S1).
- [ ] **W13-12** Every alert push's `badge` equals the device's waiting-item count across
  all hosts, excluding disabled kinds.
- [ ] **W13-13** 4 grace items due within 120 s → exactly one Summary POST and zero
  individual POSTs. A decision in the same window is still POSTed
  individually.
- [ ] **W13-14** Quiet hours: zero alert POSTs between start and end. At the end, exactly
  one Summary iff ≥ 1 enabled item is waiting. The evening summary fires at
  the configured time under the same rule. Withdrawals and badge-only pushes
  are still sent during quiet hours (PRD C4).
- [ ] **W13-15** No item is ever POSTed twice as an individual notification. There are no
  24 h or daily reminders.
- [ ] **W13-16** A kind turned off on a device → no POSTs of that kind to that device, and
  it is not counted in that device's summaries or badge.
- [ ] **W13-17** A device revoked through W9's device registry (whichever CLI W9 ships for
  revocation) receives no POST issued after
  the revocation (checked on the next send, well within 1 min).
- [ ] **W13-18** Relay unreachable → no retry, no queue, a `relay_unreachable` log line, and
  `PushStatus.failing_since` set. The next success clears it.
- [ ] **W13-19** `ask_decision` behaviour is unchanged by this wedge (no phone counts as an
  operator; B10). No push code path sends `DecisionAnswer` or
  `ApprovalAnswer`, and no new message carries a decision's prompt, detail
  or choice labels off the originating host.

Relay (relay crate tests):

- [ ] **W13-20** Requests without the daemon bearer → 401. Unknown fields or over-long
  strings → 400.
- [ ] **W13-21** A stored delivery record has exactly `{push_id, ts, kind, outcome,
  expires_at}`. `GET /records` never returns a record with `ts` older than
  7 days, even when one is still in the table.
- [ ] **W13-22** Handler logs contain no title, body, host, ref or repo. A test captures
  log output for a request whose title/body contain markers and asserts none
  appear.
- [ ] **W13-23** `template.yaml` sets the log group retention to 7 days and DynamoDB TTL on
  `expires_at`.

Sent log and visibility:

- [ ] **W13-24** `PushSentLog` returns, for the requesting device only, every attempt in the
  last 7 days, with time, kind, host, exact title/body and one of the seven
  outcomes. A 7-day-old entry is gone after the next prune.

iOS:

- [ ] **W13-25** `swift-tests-kit` and the iOS build pass on GitHub Actions, including the
  payload parser. A decision notification offers only **Open**.
- [ ] **W13-26** `[device]` (operator-verified on a physical iPhone after the relay is
  deployed; not a Cody gate):
  - `mother await` on Kobe → a `Mother · kobe` notification ~2 min later,
    stacked separately from a `tokyo` one.
  - Tapping it with the VPN off shows kind, host and ref plus the
    unreachable message.
  - Answering at the Mac → the notification is replaced by "… no longer
    needs you" and the badge drops within 2 min, also after a force-quit;
    record whether the replacement lit the screen and whether it moved in
    the list (the two unverified APNs/iOS behaviours in "Sign-offs folded
    in").
  - Opening the app removes stale notifications before the first screen
    accepts input.
  - Decision notifications break through a Focus that allows Nostromo's
    time-sensitive notifications.
- [ ] **W13-27** `infra/push-relay/README.md` lets the operator deploy from zero into
  a dedicated personal AWS account or a member account of their personal AWS
  Organization (never a Carefeed account; Q6), and contains the privacy note
  verbatim.
- [ ] **W13-28** PR body references the sequencing memo (W13) and `docs/prds/push-relay.md`,
  including its design-loop notes.

- [ ] **W13-29** Acknowledgement and withdrawal (tests, paused clock): a job fixture
  whose `attention_reasons` entry flips to `acked: true` on the next poll
  produces the replacement push (same `collapse_id`, *no longer needs you*) and drops the item from
  summaries; flipping back with a new `since` is a new item.
  **Amended (PR #542, deviation 2):** an *attention* item never pushes (W13-34), so it
  never has a notification to replace. When one is acked it leaves the badge and the
  summaries with a **badge-only** push, and no `no longer needs you` replacement is sent
  for it; the replacement exists only for an item that had its own notification. A held,
  coalesced or pre-existing item behaves like an attention item. W13-29 is therefore met
  for items that were pushed, and read as badge-only for those that were not; it is not
  ticked as written. No `ClientMsg` for
  `ack`, `answer` or `resume` is added or allowed for a `Paired` peer, and the
  existing `Refused` cases still pass.
- [ ] **W13-30** `tests/push_items.rs` passes against the shared golden table, and no
  free-text field of a job is read by the item derivation.
- [ ] **W13-31** S7a: a decision whose Mac is `away` is POSTed within 10 s of being
  raised; otherwise between 30 and 40 s after being raised if still
  unanswered; one answered within 30 s produces no POST and a
  `skipped_resolved_in_grace` line; `OperatorPresence` is accepted only from
  `OperatorApp` and `Refused` for every network trust.
- [ ] **W13-32** S5: `work_owners` keeps `Carefeed` whatever the config says, only
  grows, is shown read-only in `PushStatus`, and no `ClientMsg` changes it; a
  review on a personal host from a work owner shows no repository name.
- [ ] **W13-33** `vocab.rs`'s Mother reason table equals
  `tests/fixtures/push-vocab/reason_phrases.json` (W11's fixture), and *no
  longer needs you* passes `vocab::conforms`.
- [ ] **W13-34** Attention items (`progress_stalled`, `burn_ahead`,
  `gates_incomplete`) never produce an individual POST; they are counted in
  the badge and the next Summary (paused-clock test).
- [ ] **W13-35** No code path on the operator's machines sends a background
  (content-available) push to remove a notification; a notification the
  operator dismissed still gets its replacement exactly once (engine test:
  the publisher never emits `push_type: background`; the replacement is sent
  regardless of client state). `operator_presence` never reaches a `Paired`
  or `Tcp` peer (gating test).
- [ ] **W13-36** S5 owner sources: a Mother job with a bare `repo` and no `pr_url`
  renders no repository name on a personal host; with a personal-owner
  `pr_url` it does; a decision whose focus remote is a work owner, or has no
  remote, renders none.
- [ ] **W13-37** The relay sets `aps.mutable-content: 1` in the APNs request when
  the body's `mutable_content` is `true` and omits it when `false` (relay test
  against the `wiremock` APNs capture); `RegisterPush` carries
  `capabilities` and the stored record reflects the latest one (a
  `RegisterPush` without the field decodes with every flag `false`).
- [ ] **W13-38** `operator_presence` survives a `personal` satellite's uplink to the
  primary and is stripped in `handle_client`'s per-connection write step for
  `Paired` and `Tcp` peers only (not in `redact_for_network`); the four push
  verbs are handled only for `(Paired, Some(device_id))` at the pre-dispatch
  site and refused for `Tcp`, `Satellite` and `Routed`.

### Acknowledgement and withdrawal

Mother's `mother ack <job> <reason>` (and the broker's `ack` command) writes
`$MOTHER_ROOT/acks/<id>.json` and flips `attention_reasons[].acked` on that
host; Mother refuses it from a worker (`MOTHER_JOB_ID` set). The daemon's
2-second `mother list --format json` poll then sees `acked: true`, so:

- **An ack at the Mac clears the phone push.** The item leaves the waiting set
  within the poll interval, and the withdrawal path (S1: a passive
  replacement with the same collapse id, *no longer needs you*) updates the
  delivered notification. A satellite's ack travels the same way: its own poller
  uplinks the changed `attention_reasons`.
- **A phone never acks, answers or resumes.** Acking is an operator act
  (MC3 gates it behind `HumanGesture` in the Mac app) and B10 keeps every
  Mother mutation `Refused` for network peers. Tapping a notification opens a
  read-only screen.
- **Ack is per host.** No mutating verb is routed (B10), so the Mac cannot ack
  a Kobe job from its own panel; Kobe's job is acked on Kobe, and the push
  persists until then or until the job leaves its state.
- **Holds are not acked, they are answered.** A plain `awaiting` question and a
  `gate_hold`/`review_hold` have no ack path (only the four typed reasons do);
  they clear when the Mac answers.
- Mother's own `MOTHER_NOTIFY_SUPPRESS_WHEN_CLIENT` (opt-in since #72, default
  off) silences only Mother's macOS notification on the Mac. This wedge
  neither sets nor reads it and registers no phone as a Mother client surface
  (the `client.surfaces` capability is a Mother follow-up, not built; MC4 has
  the Mac-side use). Push and Mother's macOS notification are separate devices
  and may both fire.

## Mother crew: gates, lenses, checklist and calibration

Adopts the Mother features summarised in the memo's "Mother features adopted"
(read from Mother `origin/main` `e597389`; rechecked at `0a38549` on
2026-11-23). The repo's `.mother/crew.yml` is on main since MC5 (#290): it is
read from the job's base ref, so a worker can neither add nor loosen a gate.

- **Gates that apply:** `rust-clippy` and `rust-test` (`where: sandbox`), `swift-ci` (`make ci-remote ONLY=swift`, `where: any`), `python-test` (`where: any`, on the host, when its `when` paths match; `tests/**` and `Makefile` are among them). The relay crate (`infra/push-relay/`) is a standalone crate, not a workspace member, so `rust-test` does not run it. Until the crew config gains a `relay-test` gate (memo, "Crew config deltas"), the worker runs `rwx sandbox exec -- cargo test --manifest-path infra/push-relay/Cargo.toml` itself and pastes the result into the PR body.
  Mother runs them on the pushed head after the worker exits: sandbox gates
  through `rwx sandbox reset` / `exec` / `stop`, `swift-ci` as a plain command
  from the job worktree. Gate commands never go through the worker's Bash tool,
  so the toolchain guard does not apply to them. The worker still runs the same
  commands itself before opening the PR (`rwx sandbox exec -- ...`,
  `make ci-remote ...`) and never runs `cargo` or `xcodebuild` locally. In
  observe mode a red gate is recorded, not enforced, so the criteria above remain
  the contract; if the repo has been promoted to enforce by dispatch time, the
  same worker session gets up to two fix attempts (`max_attempts: 2`), then a `gate_hold`.
- **Reviewer lenses:** the plan's yaml block adds `correctness`, `tests`, `phi-security`, `ops-infra`. Lenses run
  automatically in parallel with adherence on the gated commit (Mother #75,
  merged since this was first written); the repo default is all four lenses
  (`.mother/crew.yml:61`), so only a `remove` entry changes anything.
- **Review depth:** **Manual Perri pass is still required** (the `perri` entry below at xhigh, then the operator's review). Lens findings are input to it, not a substitute: a lens sees only the diff (patch input is capped at 120 KB, so a large wedge will report `coverage_gap` findings), and Mother's `phi-security` checklist is written for care data, so it does not know this repo's trust tiers (B9, B10). First data to leave the operator's machines, plus a Lambda and its SAM template.
- **Checklist:** the acceptance items above carry ids (`W13-1` to `W13-38`) so
  `mother add` seeds Mother's checklist and the progress figure can use it. The
  worker ticks each with `mother check <job> --done --evidence <short ref>` only
  when its test or check has passed.
- **Calibration record** (for `mother retro`; see the memo's Estimate): after the
  job, note the job id, actual cost and active time against the numbers in the
  Target section, the ETA band shown at about 50% and whether the job landed in
  it, gate time per pass and attempts used, and any `moved_back` reason.

## Out of scope

- The Notification Service Extension and on-phone enrichment (**W16**).
  Lock-screen decision actions are withdrawn (S7, S4). NSE-based silent
  withdrawal is not planned (the filtering entitlement is not requested);
  `capabilities.nse_withdraw` stays `false` everywhere.
- Any background-push removal (v1 is replace in place plus removal when the
  app runs; Ada's memo S1 and the push PRD list silent removal only as a
  later, optional enhancement).
- Any worker-, agent- or third-party-authored text in a relay request, for
  any kind or host, including as a setting.
- Answering anything from the phone: decisions, approvals, Mother
  questions or holds, PR reviews (B10; push PRD S7).
- An "approval needed" push kind (a follow-up for Ada; count-only if ever).
- Other notification kinds (job succeeded or failed, calendar, posture,
  mail).
- Re-notifying unanswered items, or mirroring Mother's 24 h and daily Mac
  reminders. Mother's Mac notifications are not changed.
- Overriding quiet hours for decisions.
- Live Activities and widgets, Android, and non-Apple push.
- Carefeed-owned infrastructure. Deploying the relay from the job: deployment
  is the operator's README step.
- Making the Perri queue search personal orgs (PRD S5).
- Durable (on-disk) hold queue across daemon restarts. After a restart, items
  already waiting are re-derived from snapshots and treated as already
  notified. They are counted in the badge and summaries but not re-pushed.

```yaml
suggested_config:
  cody:
    model: sonnet
    effort: high
    rationale: "Daemon engine, stateless Lambda and iOS across one privacy boundary; schedule semantics are subtle. Sonnet per operator default; pure modules keep it tractable."
  redd:
    model: sonnet
    effort: xhigh
    rationale: "Allow-list marker tests over the full outbound body and paused-clock schedule tests are the contract; they must be exhaustive per kind and class."
  marty:
    model: sonnet
    effort: medium
    rationale: "Item derivation and rendering will start tangled with the engine loop; pull them into pure modules."
  perri:
    model: sonnet
    effort: xhigh
    rationale: "First data to leave the operator's machines; review payload, logging and retention adversarially."
lenses:
  add: [correctness, tests, phi-security, ops-infra]
  remove: []
```
