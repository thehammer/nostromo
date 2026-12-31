# Perri's auto mode

A **standing, revocable permission**, one per Mac and **off by default**, under which the daemon posts Perri's own
recommendation on a PR without a person answering that PR. The review posts to GitHub **as you**, with that Mac's `gh`
token. Without it, every decision waits for an answer ([perri-decisions.md](perri-decisions.md)).

This page is the contract: the rule, the wire, the order of the rules, what turns it off, what leaves a work Mac, the
audit and the threats. The screens are described in [The screens](#the-screens).

Code:
- `src/perri_auto/policy.rs`, `text.rs`: the rules, pure. `consider` is the only place a host-level rule lives.
- `src/perri_auto/store.rs`: the permission, its transitions and its file.
- `src/perri_auto/runner.rs`: `PerriAuto`, the service, and the engine's `AutoGate`.
- `src/perri_auto/{audit,github,card,cli}.rs`: the record, the one live read, the status card, the command line.
- `src/ipc/perri_auto_verbs.rs`: the local verbs, the card's publisher, a device's arm and off.
- `Shared/NostromoKit/Sources/NostromoKit/Act/PerriAuto*.swift`: the rules as a person reads them and their digest (the Mac
  app uses these too), the phone's line, sheet and store.
- `macOS/Nostromo/UI/Perri/PerriAuto*.swift`, `macOS/Nostromo/Data/PerriAuto*.swift`: the Mac's row, sheet, store and
  notification. `iOS/Nostromo/Views/PerriAutoModeSheet.swift`: the phone's views.

## The rule

- **Turned on by a person only.** A click in the Mac app on that Mac (the connection's operator nonce), or, on a
  personal Mac, a signed verb with a fresh Face ID from an accepted Act iPhone or iPad. The first time, and the first
  time after the rules change, is always at the Mac.
- **No configuration turns it on.** A `[perri_auto]` section in `config.toml` is ignored, with one warning that names its
  keys and not their values. The command line has no `on`.
- **Turned off by anyone, at once.** The Mac app without a nonce, `nostromo perri auto off`, or one tap on any paired
  iPhone or iPad, View or Act, unsigned. Nothing new is posted from then on; a review already sent stands.
- **Any repository** the token can review. There is no allow-list and no limit of its own on how many it posts.
- **Never retroactive.** Only decisions proposed while it is on.
- **It must be kept on.** Seven days after it was turned on or last kept on it is `reconfirm_due`, still posting. 72
  hours later it lapses. Restarts do not move either time.

## The order of the rules

`consider` reads one new decision. The first rule that decides wins:

1. It is on, and the decision was proposed since. Otherwise nothing happens and nothing is recorded.
2. The token's GitHub login is known and is the one that turned it on. Otherwise it **lapses** (`identity_changed`).
3. No PR is by the operator. Otherwise `own_pr`, with an audit row and a Device activity line.
4. The decision's own rules (`auto_answer`): she recommends posting, `confidence = high`, no incomplete checks, no
   refused command during her review, no secret-looking draft.
5. **The text rule**, on exactly what would be posted, the body and every inline comment. It fails on `@` before a letter
   or digit, `://`, `www.`, `mailto:`, `![`, `](`, `]:`, `<` before a letter, `/`, `!` or `?`, and an HTML character
   reference such as `&#64;`, which GitHub renders as the character it stands for. It also fails on a line a repository's bot
   could take as a command: `/` before a letter, or `bors` before a space or `:`. Otherwise `unsafe_text`. A bare approval
   always passes. Code such as `Vec<String>` fails too: the decision waits for a person, by design.
6. **The author rule**, read live per PR: an `OWNER`, `MEMBER` or `COLLABORATOR`, or `dependabot[bot]` whose account type
   is `Bot`. Anyone else, or a failed read, is `author_not_trusted`. One such PR skips a whole batch.
7. The queue shows no review by the operator on that head. Otherwise `already_reviewed`. A row that is missing, stale or
   incomplete shows nothing, so the engine checks again (below).
8. Post exactly `review_for(d, auto_answer(d))`.

A skipped decision stays an ordinary open card with the reason in `auto_skip`, and a person can still answer it. The
engine then makes its own checks: the head is unchanged, an approval's checks are all green, it is not the operator's own
PR, and `AutoGate::still_armed` holds **immediately before each POST**, for the very grant the decision was answered under.
Every arm and keep-on makes a new grant.

**Never over or beside a review that is already there.** The engine reads GitHub's own list of reviews before each post. Any
review by the operator on that head stops it, whatever its date or state, and so does one GitHub ties to no commit; in a
batch only that PR is left out. This Mac's own records (kept seven days after a decision ends) stop the whole decision: a
review it already posted on one of those heads, whoever answered, or one it could not tell the fate of. A decision with
nothing posted goes back to a person as `already_reviewed`. A new head starts over: an approval there can follow a change
request on an earlier head. A person's answer is not held to this; it is stopped only by a review made since the decision.

## What turns it off by itself

| State | Reason | When |
|---|---|---|
| `tripped` | `github_refused` | GitHub refused a review (a redirect, 401, 403, 404 or 422) |
| `tripped` | `github_rate_limited` | GitHub rate-limited it: a 429, or a 403 with rate-limit headers or a secondary limit |
| `tripped` | `outcome_unknown` | it cannot tell whether a review was posted, or it missed some of its posts' outcomes |
| `tripped` | `repeated_failures` | three posts in a row were not posted (a `ci_not_green` or `turned_off` neither counts nor resets) |
| `lapsed` | `not_reconfirmed` | nobody kept it on in time |
| `lapsed` | `identity_changed` | the token belongs to another account |
| `lapsed` | `rules_changed` | an update changed the rules; it must be turned on at the Mac again |

If an off, a trip or a lapse cannot be saved (a full disk), posting stops all the same and the write is tried again. The old
file still says on, so it is deleted, or emptied if it cannot be, and a restart loads **off**. If it can be neither deleted
nor emptied (a read-only disk), a restart before the write works would load it as on; the daemon's log warns of it.

`<state_root>/perri-auto.json` (0600) holds the permission. A file that is not a complete record loads **off**.

## The wire

Every enum is `snake_case` with `#[serde(other)] Unknown`. Goldens: `tests/fixtures/perri_decisions/*perri-auto*` (local)
and `tests/fixtures/act/*perri-auto*` (devices), from `tests/perri_auto_golden.rs`.

**The scope digest** is what a person agrees to: base64url (no padding) of SHA-256 of
`"nostromo-perri-auto-scope/2\n{rules_version}\n"`. `AUTO_RULES_VERSION` is 1 and is bumped whenever what may post
changes. A digest of another version is `scope_changed`.

**Local** (`perri_auto_v1`; `LocalOnly`, never sent to a network peer):
- `perri_auto_get { request_id }`: any local peer.
- `perri_auto_set { request_id, enabled, reconfirm, scope_digest?, operator_nonce? }`: `enabled: true` turns it on, and
  with `reconfirm: true` keeps it on; both are the operator app's alone, with its nonce. `enabled: false` is any local
  peer's.
- `perri_auto_state { request_id?, auto?, error? }`: the whole state. Errors: `not_operator_app` (then `auto` is left
  out), `scope_changed`, `unavailable`, `save_failed`. Sent again on every change to operator-app connections that asked.
- `perri_auto_log { request_id, since_ms?, limit }` → `perri_auto_log_rows { request_id, rows }`: at most 200, oldest first.

The grant is on no wire.

### The status card

`perri_auto_status { host, auto }` is the one frame about auto mode that leaves a Mac: `state`, `why_unavailable`, `trip`,
`lapse`, five times and `last_post_min` (milliseconds floored to the minute), `armed_by` and `ended_by`, `posts_since_armed`
(at most 10 000), `rules_version`, `scope_digest` and `device_arm`. Only a Mac with Perri set up sends one. The primary
(`perri_auto_status_v1`) keeps the latest per host in memory, sends it to paired iPhones and iPads, and drops it when the
host's link ends. An Apple TV, a watch, another Mac and an unauthenticated peer are never sent it.

`device_arm` says whether an accepted Act iPhone or iPad could turn it on there: `allowed`, `at_mac_only`, `switched_off`
("Perri from devices" is off), `perri_off`, `not_configured_at_mac` or `unavailable`. A work Mac always says
`at_mac_only`, and so does a Mac with no uplink, the primary included: no device's signed verb reaches one, and an arm
that names it is `host_unreachable`. Its card and its off work like any other Mac's.

### From a device

- `device_act_perri_auto { host, op: arm | reconfirm, scope_digest, proof }`: signed as `perri_auto` with tag `perri` over
  `"{op}\n{scope_digest}"`, valid 60 seconds, personal hosts only. The primary checks it, then the satellite checks
  everything again and asks `device_perri_gate`. Answered with choice `on` or `reconfirmed`. An extra field is `malformed`.
- `device_perri_auto_off { host, action_id }`: unsigned, personal and work hosts. Needs only a paired iPhone or iPad and a
  reachable host. The same `action_id` again is told the first result, so a late copy cannot turn off a permission given
  since. Answered with choice `off`.

## A work Mac

| Who | Personal Mac | Work-egress Mac |
|---|---|---|
| The Mac app there | on, keep on, off, full state, audit | the same |
| `nostromo perri auto` | `status`, `off`, `log` | the same |
| Published upstream | the card | the same card with both names blank |
| Paired iPhone or iPad, View or Act | sees the card; one-tap off | the same |
| Accepted Act iPhone or iPad | turns it on again, keeps it on, after a first time at the Mac | refused: `device_arm` is `at_mac_only` |
| Apple TV, watch | nothing | nothing |

A work Mac's card goes through `redact_for_uplink_metadata`, which rebuilds it from its allow-list. The primary refuses one
in any other shape: a name, an unknown word, a time off the minute, a digest that is not 43 characters, a count over the
cap or an extra field. No repository, PR, text, login, head or review id is ever in it. Starting a review, answering a
decision and reading a draft from a device stay refused for a work Mac.

A work Mac's keep-on is made at that Mac. Away from it for more than ten days, auto mode lapses.

## The screens

- **The Mac:** a row at the top of the Perri pane and a section in Settings ▸ Devices, with the last 20 lines of the audit.
  Turn on… shows the rules (in full until it was turned on there once under them) and takes a person's single click after
  the sheet has been up 0.6 seconds. Turn off is a plain click. One system notification says that it turned itself off,
  lapsed or has to be kept on; it names no repository or PR.
- **The phone:** a line in every Mac's block of the Perri tab, work Macs too. Turn off is one tap, with no Face ID, on any
  paired iPhone or iPad. Turn on… and Keep it on show where `device_arm` is `allowed`, to an accepted Act device: the rules,
  then a fresh Face ID every time. A Mac that is away shows what was last seen, never a current state.
- **The digest is of the rules shown.** Each app computes `scope_digest` from the text it drew and sends nothing when the
  daemon's differs. A new `AUTO_RULES_VERSION` needs its text in `PerriAutoRules.swift`; until then both apps say "Update
  Nostromo to turn auto mode on here".

## The audit

`<state_root>/perri-auto-audit.jsonl`, 0600, one fsynced JSON line per event, kept 90 days:

- `armed`, `reconfirmed`, `turned_off`, `tripped`, `lapsed`: time, who, grant, rules version, reason.
- `posted`: grant, decision, repository, number, full head, review event, **review id**, SHA-256 of the text, confidence.
- `not_posted`: the same without a review id, with a code.
- `skipped`: decision, repository, number, head, reason.

Never a title, a text, a path, her reasoning or a login. It stays on that Mac. Read it with `nostromo perri auto log
[--since 24h] [--limit N]` or `perri_auto_log`, which leave the grant out. Turning it on is refused while the audit cannot
be written.

That Mac's Device activity also shows it being turned on, kept on, turned off, tripping and lapsing, each review it posted
and each PR it left because you wrote it.

## Threats

- **No person per PR, in any repository.** A model that reads other people's PR text decides what is posted as you. Where
  your approval counts, a teammate's PR can become mergeable with nobody having looked. What bounds it is the rules above,
  the kill switch, the weekly keep-on and the audit. A member's PR can still talk her into a wrong approval.
- **No limit of its own.** Posts come only from a review a person started, over the queue as it was then, at most one per
  PR. GitHub's limits apply, and the first refusal or limit turns it off.
- **A work Mac says a little more.** Whether it is on, how many reviews it posted, when, and why it stopped.
- **Protected repositories are not exempt.** Auto mode posts on a PHI-protected repository like on any other. The
  `protected` flag limits only what devices are shown and may answer.
- **Who proposes is self-declared.** Only the run session `perri-run` may propose a decision, but a local process names its
  own session when it connects to the daemon. While a run is active, one that says it is `perri-run` could propose for the
  PRs of that run, and auto mode would judge that proposal by the rules above like any other.
- **Prompt injection.** The text rule keeps an unattended post from pinging people, linking, loading an image, hiding HTML
  or commanding a bot by `/command` or `bors`. The author rule keeps strangers' PRs out. Other bots' phrases,
  `owner/repo#1` references and suggestion blocks are not covered.
- **A review cannot be undone.** Answer a wrong approval with a later Request changes; the audit's review id and head are
  for finding it.
- **A local process that can write the state directory** could forge the file. It takes effect only at the next start, and
  only if complete.
- **The unsigned off.** Anyone with a paired device's token can turn auto mode off. It fails safe and names the device.

## Install order

The primary's daemon first, then every Mac where Perri runs, work Macs included, then the Mac app there. An older primary
cannot read the card and drops the frame. Auto mode stays off until someone turns it on at that Mac.
