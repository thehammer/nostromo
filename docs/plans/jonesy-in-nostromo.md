# Jonesy in Nostromo

**Written:** 2026-11-28. **Status:** step 1 of the migration is merged (thehammer/nostromo#555) and installed on Kobe as of 2026-11-28.

[Jonesy](https://github.com/thehammer/jonesy) is an event plane for agents: sources say what
happened, claims say which actor hears it, and a delivery engine decides when. Its own repository
holds the general vision and design (`docs/vision.md`, `docs/design.md`, `docs/prior-art.md`). This
file is the Nostromo half: why Nostromo wants it, how its ideas map onto ours, where it runs on our
hosts, and the order of the migration.

For installing the first step on a host, see `docs/plans/jonesy-switch-handoff.md`.

## Why

The operator is the integration bus today. An agent hears that CI failed, a PR merged or production
is alerting only when the operator notices and says so. Nostromo already removed two of those
relays: a focus can follow a terminal, and a focus is told when a Mother job it queued moves. Jonesy
is the general form of the second one, so the same machinery can carry everything else that reaches
the operator.

The target is a Nostromo where anything that can flow to the operator can also be seen and handled
by an agent, and the operator's queue holds decisions, each with its evidence, rather than
notifications.

## How Jonesy's ideas map onto Nostromo

| Jonesy | Nostromo |
| --- | --- |
| Actor | A focus (its tag) |
| Session | The `claude` CLI the daemon hosts for a focus |
| Presence | The session manager's state: idle, mid-turn, stopped, no session |
| Subject | `mother://job/<id>`, `github://owner/repo/pull/N`, `calendar://<account>/<series>/<instance>`, later a terminal, a ticket, a thread |
| Claim | "This focus queued this job" (the verified origin), and its PR about the job; a subscription the user configured (`[[subscriptions]]` in `config.toml`) |
| Source | The job feed (`src/mother/notices/source.rs`); the github-relay (`src/data/relay_source.rs`); the `gh` poll, through Jonesy's GitHub source; Fred's calendar monitor (`src/mother/notices/calendar_source.rs`); peer messages a hosted session receives (`src/mother/notices/peer_traffic.rs`, observed only) |
| Observer | A view that wants every event under a prefix, with no batching or caps: Perri's PR queue, the authored-PR list |
| Sink | `SessionManager::inject_notice`: written now to an idle session, queued behind a turn otherwise |
| Level | `NotifyLevel`: wake, quiet, off, per focus and per job |
| Host | The notice engine's `state.rs`: job records, notice text, audit lines |

Nostromo keeps its own vocabulary on the wire and in the audit log. The mapping happens at one edge
(`state.rs`).

## What moves, and what does not

| Today | With Jonesy | State |
| --- | --- | --- |
| Batch windows, holds, the hourly cap, the loop guard | `jonesy-core`'s delivery engine | Done (#555) |
| Reading the job feed, change detection, the restart check | A Jonesy source, in this repo | Done (#555) |
| PR merged / closed | Jonesy's GitHub source, routed by the focus's claim on the PR | Done (#555) |
| The notice text `<nostromo-mother-job …/>` | Unchanged: Nostromo renders a job's item | Kept |
| `mother-notices.json` | Moves into Jonesy's log and stored claims | Next |
| `TurnAuthor` / `TurnOrigin` for notices | One general `event` origin | Next |
| The github-relay | A Jonesy source (`src/data/relay_source.rs`). The plane is its one consumer; Perri's queue and the authored-PR list observe the plane | Done |
| A PR that needs attention (failing checks, requested changes, comments) | For a PR a Mother job opened: told to the job's focus as `pr_needs_attention`, without a click, when `authored_prs_auto_tell` is on (off by default) | Done |
| The same for PRs a focus opened itself | A PR notice in a hub lane of its own (`pr`): its own message kind, hourly cap and loop guard, drawn as the daemon's in the transcript. Same flag | Done |
| Raw relay events (reviews, new commits, checks) to a focus | Routed by claims on PR subjects, in the PR lane | Done (relay-covered repos; Linked/OnBranch PRs) |
| A review request to Perri | The `review` lane: `pr.review_requested` naming the user, told to the built-in Perri focus behind `perri_review_wake` (off by default) | Done (relay-covered repos; direct requests) |
| Calendar entries starting soon | Fred's calendar monitor announces `calendar.starting_soon` per instance, lead from `[agents.fred]`, off by default; nobody claims it yet | Done (Microsoft calendars) |
| Claims a user configures | `[[subscriptions]]` in config.toml (macOS: `~/Library/Application Support/nostromo/config.toml`), a standing instruction per subscription, the `subscription` lane, behind `focus_subscriptions` | Done (calendar source) |
| The `gh` poller deciding what to probe | Driven by claims on PR subjects | Later |
| The tracker's CI poller, authored-PR list | GitHub source events (checks, reviews) | Later |
| Terminal follow | On a hub lane of its own (`terminal`). Follow still decides what is sent and when (its line handling, redaction, caps and flood pause are the terminal's digester); the lane writes it into the session. Behaviour unchanged (see "Followed surfaces") | Done |
| Peer messages between sessions | Claude Code's own transport stays; the daemon observes what its sessions receive (`peer.received` on `peer://<to>/<from>`), audits it and flags suspected loops, behind `observe_peer_messages` (off by default); nothing is told | Done (received messages; hosted senders by verified pid) |
| Mother's `awaiting` pushes, approvals, decisions, job completions | The operator as an actor with push sinks (the Mac, the phone through the direct APNs sender), so caps, quiet hours and repeat-dropping live in one place. The answer to an approval stays outside: it is a reply, not a fact | Later (see O-1) |
| Tracker changes shown to agents (the `<nostromo-note>` in front of the user's next message) | A plane event that rides along and never wakes, with audit and a cap | Later (see O-2) |

## Where it runs

**In `nostromd`, as a library.** Delivery needs presence, and the session manager owns presence.
The engine's lock discipline (compute under one leaf lock, release, then call the session manager)
depends on calling it directly.

**One hub per host, no routing between hosts yet.** The backplane settles this:

- Sessions live on the satellites (Sendai, Kobe); the primary (Tokyo) hosts none. Delivery therefore
  happens on the satellite that holds the session and the claim.
- Kobe only dials out and its egress profile is `work`: metadata only. Work sources (the GitHub
  relay, Sentry, Jira, Slack) are ingested on Kobe and never leave it.
- Today's notices are host-local, so parity needs no federation.

The rule: an event is ingested on a host allowed to hold its data class, and delivered on the host
that holds the claim. Between hosts only what the egress profile (B9) allows may travel.

Kept open so federation is additive later:

- The envelope carries `host`, and actor ids are host-qualified.
- Jonesy's data classes map onto the egress profiles: `personal`, `work`, and the PHI override.
- Events get their own backplane topic, so W12's sequence numbers and resume carry them. Jonesy's
  log stays the durable copy, because the replay rings are in memory.
- B10 extends unchanged: a forwarded event can inform a session on another host. It never answers
  an approval, a decision or a Mother hold.

The likely first cross-host step: Tokyo, always on, receives personal-class webhooks while the
laptops sleep and forwards them to the satellite holding the claim.

## Followed surfaces: terminals now, browser windows next

Decided 2026-11-28. The general design is "Followed surfaces" in Jonesy's `docs/design.md`; this is
how it lands here.

**The model is driver and navigator.** Usually the operator drives and the agent navigates: it
follows with consent, thinks, and stages commands the operator can place at the prompt and run. That
is terminal follow plus staging today. Browser windows are coming and want the same thing. The
agent driving while the operator watches is wanted too, second.

**Terminal follow is not ported onto Jonesy as it stands.** It does not fit the delivery engine
today, and forcing it would change how follow behaves:

| | Terminal follow | Jonesy's delivery engine today |
|---|---|---|
| When | About 0.8 s after output settles (0.2 s at a prompt); at most every 10 s while output never settles | A 30 s batch window, 2 min maximum |
| How often | 60 deliveries an hour, with its own flood pause | 6 event turns an hour |
| What merges | Each delivery is new text, appended | One item per subject, newest facts replace |
| Turn kind | Its own transcript origin; never merged with a job notice | One message for everything an actor is told |

So Jonesy gets **lanes** first (a bucket per focus and kind, each with its own window, budget and
item shape), and follow moves onto a lane with a zero window and its own budget.

**Follow already contains the digester.** The pieces map one to one:

| Digester part | In `src/terminal/follow/` today |
|---|---|
| Buffer | `LineAssembler` (lines), `screen_snapshot` (full-screen programs) |
| Settled | `DeliveryPolicy`: `SETTLE_QUIET`, `PROMPT_SETTLE_QUIET`, `MIN_SUSTAINED_INTERVAL` |
| Affordable | `DeliveryPolicy`: the flood thresholds, `MAX_DELIVERIES_PER_HOUR`, the screen-hash skip |
| Redact first, cap second, fail closed | `deliver` / `deliver_snapshot`, `Delivery::Withheld` |
| Log and state shapes | `DeliveryKind::Lines` and `DeliveryKind::Screen` |
| Pull detail | `nostromo.read_terminal_screen` |
| Proposals | `nostromo.terminal_staging`; a staging-only follow is proposals with no observations |
| Consent | The follow invitation and its sheet |

What is missing is what makes the buffer smart:

- **Significant.** Today every settled burst is delivered. A command's exit code, a test summary or
  an error pattern should wake; an unremarkable burst should be quiet and ride along with whatever
  wakes the focus next, including the operator's own message.
- **Expected.** The agent says what it is waiting for ("when the build finishes") and is woken for
  that, not for everything in between.
- **Backoff.** When the agent did nothing with the last few deliveries, the interval widens.
- **A staged command's outcome.** When the operator runs a command the agent staged, its exit is
  told to the agent as the result of its own suggestion.

**The browser** is a second digester behind the same interface: settled is a committed navigation,
a finished load, a quiet network and DOM; significant is a new URL, a console error, a failed
request, a dialog. Page text is untrusted content and never wakes a focus or satisfies an
expectation; structure does. Consent is per window and per site. Proposals are a link or a form
value offered, as staging offers a command.

**Order.**

1. Lanes in `jonesy-core`. Done.
2. Terminal follow onto a lane, with its behaviour unchanged. Done: see "The terminal lane" below.
3. Significance, expectations and backoff for the terminal.
4. The browser digester, the operator driving.
5. The agent driving: its own actions come back as tool results, and every observation says who
   caused it, so the loop guard counts only changes the agent did not make.

### The terminal lane

`src/mother/notices/terminal_lane.rs`. Follow's one way of telling a follower anything
(`FollowManager::inject_notices`) used to write into the session directly. In the daemon its sink is
now `PlaneSink`, which hands the same text to the hub.

- **Each hand-over is one entry of the terminal's log** (`Event::append` in Jonesy): subject
  `terminal://<id>`, kind `terminal.output`, the text as untrusted content.
- **The lane has no window, no cap and no loop guard**, and is looked at the moment something is
  handed over. Follow's own policy already decided that now is the time.
- **The notify switches do not apply.** A focus follows a terminal because the operator invited it.
- **The message is the same bytes.** Entries that go together are joined in the order they were
  produced, across terminals, by the function the session queue itself uses
  (`session_manager::combine_injected`): a blank line between, and past 48 KiB the oldest deliveries
  after the first are left out and counted. A test injects the same parts both ways and compares.
- **Stopping a follow** takes back what waits about that terminal (`Hub::retract`), as
  `drop_injected` did.
- **Nothing is stored or audited by the plane.** A new daemon follows nothing; follow keeps its own
  audit log.
- **A follower with no live session loses the output**, as before, and what waited for a turn to end
  is dropped if the session exits instead.
- **A hand-over is written to a live follower exactly once**, whether it wakes the session, waits
  behind a turn or another message, or is replaced while waiting.
- **Fixed (2026-11-29): a hand-over could be written twice.** The host check after PR #585 found a
  follower handed four hand-overs it had already read, in one message. Cause: the engine learns a
  message was told only when that message's own turn `Started` arrives, so between the session
  writing a queued message and the CLI echoing it, the lane still held its items as untold, and a
  replacement built from every untold item wrote them again. Separately, `login::on_turn_started`
  bound echoes to a single `written` slot: when the CLI began a turn of its own between a write and
  its echo, the session wrote again, overwrote the slot, and the echoes were bound to the wrong
  messages. Fixes: Jonesy `12c5728143cbd224ae43e43f28fa59861dda5460` (`merged` holds only what is
  actually waiting plus the fresh items; a written but unechoed message is never offered again),
  and in Nostromo `login.rs` keeps a FIFO of written messages (each with its tracker note) matched
  to echoes in order. Tests: `a_follower_reads_each_hand_over_once_*` (`notice_inject_tests.rs`),
  `a_hand_over_never_rewrites_one_the_session_already_wrote_while_its_echo_is_pending`
  (`terminal_lane_tests.rs`), the same for job and PR notices (`told_once_tests.rs`), and the FIFO
  unit tests in `turn_note_tests.rs`. The exact host sequence was not reproduced; the host's repeat
  is inferred to be this gap.

What differs from before, on purpose or by necessity:

| | Before | Now |
|---|---|---|
| Output that arrives while an earlier delivery is running its turn | Queued in the session, visible in its queue | Held by the plane until that turn ends, then written (or queued behind what the session started next) |
| A delivery while one waits behind the user's queued message | A second message after the user's | Joins the one already waiting, ahead of the user's |
| The key a terminal turn is written under | The terminal's id | `terminal-follow:<focus>#<generation>` (a message class of its own, like a job notice) |
| More than 200 hand-overs waiting for one turn | All kept until the size cap | The newest 200; the rest are counted with the left-out deliveries |

A selection the user sends from a terminal is not a follow delivery and is still written directly.

What the lane makes possible next is step 3: with every delivery passing through the engine, an
unremarkable burst can be quiet and ride along with the next thing that wakes the focus.

## Sources, in the order we want them

Each step adds one new kind of difficulty. The existing agents are where an unclaimed event goes.

1. **Mother jobs** (done) and **terminal follow** (done, on its own lane). Peer messages are observed (done: received
   messages, audit and loop detection only; see "Next" for what follows).
2. **The PR loop:** checks, reviews, mergeability. Claimed by the focus that opened the PR; review
   requests go to Perri. Review comments are the first untrusted text. Partly done: a focus is told
   when a PR it owns needs attention (see "Next" below for what is missing).
3. **After it ships:** deploys (ECS), Sentry, Datadog monitors. Claims pass from a PR to the release
   it rode in. The first rule that starts a triage session.
4. **Tickets and time:** Jira (new assignments to Archie), timers, and silence (no review in two
   days). Huey's morning report reads the night's event log.
5. **People:** Slack, mail and calendar (Fred), meeting transcripts. Most untrusted text, so last,
   with "prepare, then the operator approves" as the default. The calendar arrived first, as facts
   only (ids and instants, no title), so it carries no untrusted text; see "The calendar source".
6. **The workstation:** working tree, local services, operator presence, Bishop's posture.

PHI: Sentry payloads and mail from the Carefeed side are classed sensitive by default. They stay on
Kobe and out of every log.

### The calendar source

Fred's calendar monitor (`[agents.fred] starting_soon = true`, off by default; `starting_soon_lead_minutes`,
1 to 120, default 15) announces each upcoming calendar instance a lead time before it starts, as an event
of kind `calendar.starting_soon` from source `calendar`. The source is agnostic: it knows no consumer and
writes into no consumer's folder. Without a subscription nobody claims `calendar://`, so an announcement
reaches observers only and costs nothing; a user-configured subscription claims it (see "Subscriptions"). Code: `src/mother/notices/calendar_source.rs` (the pure source) and
`src/data/calendar_monitor/` (the Graph read and the view).

**Subject.** `calendar://<account>/<series_key>/<instance_key>`, or `calendar://<account>/single/<instance_key>`
for a non-recurring entry. `<account>` is the Fred account label (`default` in legacy mode); the keys are
the first 32 hex characters of SHA-256 over the raw Graph id (Graph ids hold `/`, `+`, `=`, which would
break prefix claims). Claims that work: `calendar://work/*`, `calendar://work/<series_key>/*`,
`calendar://work/single/*`, and the exact subject. `series_claim(account, series_id)` and
`instance_subject(...)` hash for a caller who knows the Graph id.

**Facts**, exactly: `account`, `series_id` (absent for a single entry), `instance_id` (the raw Graph ids),
`start` and `end` (RFC 3339 UTC, `%Y-%m-%dT%H:%M:%SZ`), `lead_minutes` (a number), `announced_at` (the instant the announcement was made, same form as `start`; a re-announcement carries its own). The event id is
`<account>/<instance_key>/<start_ms>/<lead>`, with `/r<round>` appended for an announcement made again
after a take-back (see below). No title: it is never read.

**Rules.** The monitor reads Graph `calendarView` for `[now - 24 h, now + 26 h]` every 60 s, with
`$select=id,seriesMasterId,type,start,end,isCancelled,responseStatus,isAllDay`, through the Graph client
Fred shares. The engine's 1 s tick evaluates the last read against the wall clock. All-day, cancelled and
declined instances are skipped; so is every instance when the last read is older than 150 s. An instance
that has started is silent; one inside its lead that is not yet announced is announced now (so a lead that
passed while down or asleep, before the start, is announced at once).

**The announced set.** `(account, hashed instance, start, lead)` is kept in `mother-notices.json` under
`calendar_announced` (absent while empty, and not loaded with the monitor off), so a restart announces
nothing twice. Entries whose start is over 24 h old are pruned. The set holds at most 512 entries
(`ANNOUNCED_MAX`): only entries that have already started are evicted, oldest first; when the set is full of
future entries nothing new is announced or recorded (one count-only warning) until room appears.

**Moved is not withdrawn.** `NoticeEngine::calendar_read` returns a `ReadOutcome { withdrawn, moved }` (subjects,
disjoint). *Withdrawn*: an announced, not yet started instance that is now cancelled, declined, or gone from a
complete read that covers its old start. *Moved*: an announced, not yet started instance that is present, not
cancelled or declined, with a different start (a move to a time that has already started is still *moved*;
nothing new is announced for it). A read with skipped or undeserializable items is incomplete
(`CalendarRead::skipped > 0`): it reports no "gone" withdrawals, still reports cancelled, declined and moved
instances it contains, and announces what it parsed.

**Order contract.** Within one `calendar_read` call the take-back set (`withdrawn` and `moved`) is computed
**before** anything is announced. A consumer that routes announcements (the focus subscriptions lane) must
apply the take-backs of that call strictly before routing the announcements of the same call, so that for a
move it ends up holding exactly one announcement, for the new time.

**Return.** A taken-back entry stays in the store marked `retracted` (keys absent while default). When the
same `(instance, start, lead)` is due again (a meeting moved away and back, or declined and re-accepted,
before it starts) it is announced once more with `round` raised by one and the event id suffix `/r<round>`,
so the hub's repeat memory does not drop it and a restart announces nothing twice.

**Sleep.** While the Mac sleeps nothing runs. The monitor decides by wall clock in steps of at most 10 s,
so after a wake it reads again within about 10 s and the announcement follows that read.

**The view.** The monitor publishes a read-only `CalendarView` (ids, instants and flags; Fred data of class
`Sensitive`, no `Serialize`) for other daemon readers: the upcoming window, and an hourly read of each
watched series over `[now − 31 d, now + 35 d]` (`SERIES_LOOK_BACK_DAYS` / `SERIES_LOOK_AHEAD_DAYS`; widening the read added no request; with `focus_subscriptions` on, every id of the subscriptions' `calendar` selectors with a series feeds the watched set; at most `MAX_WATCHED_SERIES` = 32 series are
read, one paged request each per hour, and a warning with counts is logged when more are watched).
`CalendarView::series_instances` answers `Known` or says why not (`Incomplete { skipped }` for a read that
skipped items, `OverWatchLimit` for a series beyond the limit). With the switch off or Fred disabled no task
runs and nothing reads Graph; the view says `NotSetUp(MonitorOff | FredOff)`.

### Subscriptions

The first claims a user configures. With `focus_subscriptions = true` in `config.toml` (default off, read at
start), each `[[subscriptions]]` table gives a focus a claim on a subject (a `calendar` selector: a series, one
single entry or one occurrence; `{ account }` alone and a raw `subject =` are refused, see below) with a standing **action** (a template with the placeholders
`{account}`, `{series_id}`, `{instance_id}`, `{start}`, `{end}`, `{lead_minutes}`, `{announced_at}`, each filled only from a fact
that passes its own check; a fact that fails refuses the message). The `subscription` lane tells the focus
each matching event with the action. The first user: the built-in Teri focus subscribes to one series with
`/standup-report --instance {instance_id} --meeting-start {start}`; nothing in the daemon knows about
stand-ups. The file is `~/Library/Application Support/nostromo/config.toml` on macOS
(`~/.config/nostromo/config.toml` only as the fallback); both are protected paths of the approvals engine,
so an agent session writes there only with the user's approval of that very write. Full reference (shape,
trust rule, message bytes, lane rules): `docs/mother-focus.md`, "Subscriptions (configured)".

- **One generic lane, by derived subject.** A subscription `N` with pattern `P` claims
  `subscription://N/P`; a first-reported source event on `S` is republished on `subscription://N/S` for each
  matching subscription (facts plus the subscription's name, rendered instruction and definition), so
  delivery and retraction need no knowledge of the source. Key `subscription:<tag>#<gen>`, its own queue class
  and transcript origin kind `subscription`; policy: 10 s window, 6 turns an hour, 2 h hold.
- **Live configuration.** A task checks the file's modification time every 5 s and applies the new set:
  a removed or changed subscription (by name and definition hash) is released and what waits for it is
  retracted; a file that does not parse keeps the last good set. A file read mid-write must not wipe the
  set: at most 1 MiB, a zero-length read is ignored, a set that removes or changes a subscription applies
  only when two polls read the same bytes (a set that only adds applies at once). The set is published on a `watch` channel:
  the calendar monitor's watched series (`calendar_series()`) and any other reader (`calendar_series_for(tag)`)
  take it from there. There is no second copy of which series matter.
- **Take-backs.** `State::calendar_read` and `calendar_due` return the take-backs' effects; the take-backs of
  a call run before that call's announcements are routed (the order contract above), so a moved meeting
  leaves one message, for the new time, and a message already handed to a busy session is withdrawn.
- **A restart.** What waited is kept in `subscription_focuses`: the derived subject, the kinds and the facts
  `subscription`, `definition`, `start` and `announced_at` (an instant, checked against the lead window at confirmation; a legacy item without it is restored without it), nothing else (no instruction, no Graph id: the store is not a
  source of text). It is not delivered until a calendar read confirms its instance unchanged and not
  started, and then it is **rebuilt**: the facts from the read (`calendar_source::facts_of`), the
  instruction from the current configuration (`Template::fill`); `confirm` is the only way back into the
  lane. Otherwise it is dropped (`subscription_dropped`, `stale`, or `invalid` for an item that is not what
  this daemon wrote or fails a check).
- **Quiet series.** The same series read yields a per-series activity summary (`SeriesActivity`: `Known
  { past, ahead }` or `NotFound` for a Graph 404; absent when the read was incomplete or failed). The pure
  rule `subscription_quiet::assess` marks a series-form subscription quiet when every id answered with
  nothing ahead; `State::series_activity` warns once per subscription per run (log plus `subscription_quiet`
  audit, counts only) and re-arms when it is no longer quiet. Nothing is sent to a session.
  `calendar_series_for(tag)` returns **every** id of the tag's subscriptions: a reader must query
  `series_instances` for each and merge, or it shows an ended series' empty days.
- **Selectors.** Accepted: `{ account, series_id }`, `{ account, series_ids = [..up to 4..] }`, `{ account,
  instance_id }`, `{ account, series_id,
  instance_id }`: each names ids an outside party or a new event cannot mint. Refused at load: `{ account }`
  alone (every entry of the account, so an invite or an agent with a calendar connector would choose the
  times that reach the instruction) and any raw `subject =`. A filled `series_id`/`instance_id` must start
  with a letter or a digit so it cannot read as a flag.
- **Focus not open.** A subscription whose focus is closed, or absent from the last registry push, publishes
  nothing and is logged once per subscription per run; it is live at once when the focus appears. An open
  focus with no session holds `session_not_running` and is told behind its next turn; the plane never
  starts a session.
- **Loop guard.** A time-based source has no event an agent can cause, so no `Caused` signal is sent; the
  hourly cap bounds the lane. A future source whose events agents can cause (an agent-set `time://` timer)
  must send `Caused`, like `note_pr_push`.

## What the Mac app becomes

- **One decision queue:** everything that needs the operator, from every source and agent, ranked,
  each with evidence and a recommended action. It absorbs Mother's attention list, the approval
  cards and the "Waiting on you" strip.
- **An activity rail:** what agents handled without asking, one line each.
- **Event cards:** the envelope the agent got, drawn for a person, with untrusted text marked.
- **Claims per focus:** what each focus is waiting on, and until when.
- **Presence as a source:** which focus is on screen, typing, in a meeting, away. It sets what may
  interrupt.

The measure to watch is **relays per day**: operator messages that tell an agent something a source
already knew. Each one names a missing source.

## Decisions taken

- **Rust, in-process.** Parity was the constraint: the notice engine's code and its 148 tests moved
  rather than being rewritten.
- **A separate, public repository** (Apache-2.0), consumed as git dependencies pinned by revision.
  The crate boundary keeps Nostromo's vocabulary out of Jonesy. A Jonesy change reaches Nostromo only
  when the two `rev` values in `Cargo.toml` move.
- **Sources in-process first.** The out-of-process plugin protocol waits until someone wants a
  source that is not Rust.

## Next

**Finish routing what the relay reports into the PR lane.** The first slice is done: a focus that
owns a PR it opened itself claims it, and the relay's reviews, pushes and finished checks are told as
they happen. What is left:

- The `gh` poller asking only about claimed PRs. It probes Mother-job PRs for merge state through
  `gh pr view`; driving it from claims widens its probe set to Linked and OnBranch PRs, so it needs
  its own rate decision.
- Follow-ups to the review lane (a review request waking Perri, now done for direct requests on
  relay-covered repositories):
  - **F1 Team requests.** Needs the relay to say a `reviewer` is a team (a github-relay change) and the
    daemon to know the user's teams. CODEOWNERS auto-requests teams on most PRs, so it would wake Perri
    often.
  - **F2 Poll-only repositories**, with the per-event notices from the poll below.
  - **F3 Starting a Perri session for a request.** Risks: cost with nobody watching, an agent started by an
    outside party's action, no user turn to bound the loop guard. Needs an explicit opt-in, budget-posture
    gating, a daily cap and a visible "started by review request" marker.
  - **F4 Requester login** (a github-relay `sender`), drawn as a fact.
  - **F5 Which Perri.** Waking a focus by agent name, or a chosen review focus, instead of the built-in tag.
- Claiming a PR opened while the list is `Idle`. A relay `pr.opened` by the operator, on a PR nobody
  claims, could read that one PR even when idle, under the existing relay read cap. That changes the
  list's posture rules.
- Per-event notices from the poll (diffing snapshots into review, commit and check events for
  personal-account repositories), and telling an owner that its PR merged or closed.
- Review and comment bodies, drawn fenced as untrusted content. The relay sends none.

- Follow-ups to subscriptions (done for the calendar source):
  - **S0 Account-wide subscriptions** (`{ account }`, refused today because anyone who can put an entry on
    the calendar chooses the times the instruction fires). Could be made safe by a per-subscription rate,
    by excluding entries the user organised or that were created in the last N minutes, or by an explicit
    `allow_all_entries = true` acknowledgement that spells out the risk.
  - **S1 Agent-managed subscriptions.** A tool such as `nostromo.subscribe` would let an agent propose a
    subscription. Risks: an agent (possibly steered by untrusted text it read) writing standing instructions
    to itself or another focus is a persistence channel for prompt injection. It must never take effect
    without a user's approval of the exact rendered action and subject (an approval card like the follow
    invitation), must be limited to the calling focus, capped in number, audited and revocable from the app.
  - **S5 Tell the subscribed focus when it goes quiet.** A facts-only note in the subscription lane, for
    example `<nostromo-subscription-quiet name="…" case="past_only" series="1" />` with an advisory and no
    instruction. Risks: a turn the user did not ask for (tokens, attention); the agent may "fix" it by editing
    `config.toml` (a protected write, but a prompt-free session could make it, steered by nothing more than a
    quiet signal); a flapping series would re-arm and re-notify. Bounds: once per subscription per run,
    behind its own switch, never carrying ids. Owner decision.
  - **S6 Warn at start when subscriptions name series but the calendar monitor is off.** One warning and one
    audit per run, in `nostromd.rs` (deferred while the session-autostart change touches that file).
  - **S7 Subscriptions on an account the monitor does not read** (the monitor reads one Microsoft account).
    They never get a quiet verdict. Warn once, as S6 does.
  - **S3 Kind filters** (`kinds = ["calendar.starting_soon"]`) once a source emits more than one kind.
  - **S4 A settings UI** for subscriptions in the Mac app (the daemon would write `config.toml` on the
    operator app's request only, like the notice switches).
  - A general scheduler: a `time://` source (cron-like, for things like the Huey focus's periodic checks)
    is just another source. It publishes `time.due` events on `time://<schedule>/<occurrence>`, `time://`
    joins `SUBSCRIBABLE_PREFIXES` with its own fact allowlist, and a focus subscribes to it with this same
    `[[subscriptions]]` table and action template, delivered in the same lane.

Peer messages (observed, first slice done). Owner decisions: **O1** what happens on a suspected loop beyond the
audit (a Mac marker, then a quiet facts-only note to the sessions in the loop); **O2** whether a peer send
during a notice turn counts as caused work (decide after a week of `sender_turn: "event"` counts). Follow-ups:

- **P1 The operator's view** (O1a): an optional `peer` block on the LocalOnly `MotherNoticeState` frame, and the Mac marker.
- **P2 Telling the sessions in a loop** (O1b): a quiet, facts-only, daemon-drawn note, never a wake.
- **P3 Send-side observation**: `SendMessage` calls to unhosted peers and `[Cross-session delivery notice]` outcomes.
- **P4 Peer traffic in Jonesy's chain** (O2): `Caused` for a send from a notice turn; a peer-begun turn counting toward the chain needs a Jonesy `Author` kind first (a separate Jonesy plan).
- **P5 Delivery by the plane**: a Nostromo-owned message tool routed through a lane (a product decision).
- **P6 Persisted counters**, if a restart forgetting a loop in progress matters.

After that, in the order above: significance and expectations for the terminal, the browser.

### Other things to move onto the plane (a scan on 2026-12-18)

A quick scan of what still reaches an agent or the operator without going through the plane. It is not an
audit. Nearly everything written into an agent's session already goes through it; the one other path is
terminal follow's fallback when no engine is attached. What is left is mostly aimed at the operator.

- **O-1 What reaches the operator (first).** Mother's `awaiting` prompts, approvals, decisions and job
  completions reach the phone and the Mac through paths of their own. Make the operator an actor with push
  sinks, so caps, quiet hours and repeat-dropping live in one place. The direct APNs sender gives the phone
  sink. Needs first: a notion of urgency (the plane's lanes have none, and the operator's attention is the
  scarce resource), and a rule for what may interrupt (presence as a source, see "What the Mac app
  becomes"). An approval is a question, not a fact: the plane carries that it is waiting, never the answer.
- **O-2 Tracker changes shown to agents.** Today a tracker change reaches a session as a `<nostromo-note>`
  in front of the user's next message. Carried as a plane event in a "rides along, never wakes" lane it would
  gain audit and a cap. The gain is small, because it already wakes nobody. Do it with O-1, or when a second
  ride-along kind appears (the device-source line is one), not alone.
- **O-3 Pollers become observers.** The tracker's check poller and the authored-PR list read GitHub on their
  own cadence. As observers of relay and poll events they would cost fewer `gh` calls and agree with what
  agents are told (the `gh` poller driven by claims is the same idea). Poll-only repositories have no relay,
  so a poll source with per-event notices has to exist first.

Stays off the plane: the user's typed messages, device messages from the Act tier (the operator's own signed
words, never capped or loop-guarded), and the answers to approval requests.

## Known gaps

As of 2026-11-30.

- Fixed (2026-11-30, found by the host check): a summary's reason was repeated on the next update. The
  update item carries the summary's `reason` as a fact (so a replacing message keeps it), but it was drawn
  on every element that had it, so a focus read the same reason twice after a push. Now `reason` is drawn
  only where the item's states include `pull_request.needs_attention`, and a check result for a head other
  than the last told reads `(new commit <head8>)` (`E_NEW_HEAD`, `Ledger::last_head`). Tests:
  `the_host_sequence_tells_the_reason_once_and_names_the_new_commit`,
  `a_new_commits_failure_while_the_summary_still_waits_replaces_it_with_one_message`,
  `a_reason_is_not_carried_once_the_summarys_message_was_written`.
- Remaining: a queued summary the session writes before an update's 30 s window closes is followed by a
  second message. One message needs a Jonesy rule or a zero PR-lane window.

- Claims are in memory, rebuilt from job records at startup and on each feed pass.
- Review lane (`perri_review_wake`): only the built-in `perri` focus is woken; other focuses running the
  perri agent are not.
- Team review requests are not told (the relay's `reviewer` cannot say it is a team, and team membership is
  unknown).
- The relay names no requester, so none is told.
- Poll-only repositories: requests reach the queue list only.
- The user's login comes from one `GET /user` at daemon start (retried every 60 s); nothing is told before
  it is known.
- A request reported while the relay was disconnected is never told (the reconnect reconciles the queue
  list, not the lane).
- A request made by the user (or an agent acting as the user) cannot be told apart from anyone else's: the
  relay sends no sender.
- Any review the user submits counts toward Perri's loop guard while she is in an event turn, even one
  posted from another focus.
- PR outcomes are deduplicated twice: Jonesy's staged events, and the older per-job `pr_final`
  guard kept in front for parity.
- Job titles travel as facts. They are agent-written text and belong in the content lane; they stay
  facts for now so the notice is byte-identical.
- The `gh` poller picks its candidates from job records, not from claims.
- The summarised notice learns a PR's state only when the authored-PR list reads it: on relay events
  for the repositories the relay covers, otherwise only while someone looks at the list. Per-event
  updates need the relay, so a poll-only (personal-account) repository gets only the summary.
- A PR opened while the list is `Idle` (the operator away, or no app connected) is claimed only when
  demand returns, which costs one full reconcile. Claims already held keep routing meanwhile.
- A PR a Mother job opened gets no per-event notices: its focus hears it through the job. Its pushes
  do count toward the loop guard.
- What was told about a claimed PR (the ledger that stops a relay event and a summary telling the same
  thing) is in memory: a restart forgets it, and the next summary may repeat a check or reviewer. A drop
  of a PR item (a switch, a closed focus, the 24 h expiry) forgets the PR's whole ledger, which can repeat
  something told earlier but never swallows news. If the list reads a PR while its update still waits and
  the update is dropped later, the pill is already cleared.
- Self-echo: a push during a notice turn is not told and counts toward the loop guard; a push in the 120 s
  after a turn that ran is not told and does not count. A discarded turn opens no window.
- Claims include draft PRs: a failing check on a draft wakes its owner.
- A row whose owner is `unknown` or `closed` neither claims nor releases (an empty focus registry after a
  start looks exactly like that); a truly closed focus is released by its departure or the 14-day expiry.
- The relay's check-run names can differ from the list's failing names, so a failing check may be told
  twice, never swallowed. The relay's `check_suite` pseudo-check is ignored.
- A relay-missed revert to a head a push superseded waits for the next relay event.
- Relay events carry the relay's per-delivery id (`event_id`); `Hub::first_report` gates them in
  `State::ingest_relay`, so a redelivery of one webhook is told and shown once, and two reviews with
  different ids are both told. The id does not dedupe two webhooks about one fact (the ledger does). Events
  with no id, or an id starting with `-`, rely on the ledger alone, as do ids the hub forgot (4096).
- Merges and closes carry no id: the relay sends no closing time, so an id could not match the poll's, the
  stage already tells each claim once, and an id would hide a later report from a late claimer.
- A late claimer misses what was first reported before its claim and the summary does not carry: an approval,
  a passed check or a push. A redelivery after the claim is not told; the summary path tells what still
  needs attention.
- The relay carries no review body, so a review is told by who and what state, never its text.
- Which PRs were told directly is kept in memory: a restart forgets a fix-and-fail loop in progress.
- If the newest queued terminal message was already written when a follow stops, another terminal's
  output in the same message can be told twice (Jonesy now withdraws only the newest message).
- The envelope is CloudEvents-shaped but not yet CloudEvents: Jonesy's envelope now has an event
  `id`, but none of Nostromo's sources sets one yet (follow-up: id-based dedupe); there is still no
  verification record or data class (Jonesy's `docs/design.md`, "Planned additions").

**Calendar source (known gaps).**

- Microsoft only; Google calendars (different ids, a second auth path) come later.
- One Microsoft calendar per daemon: the shared Graph client.
- No title is carried.
- An occurrence the organizer deleted reads as no instance, not as cancelled.
- A withdrawn or moved announcement is reported but nobody acts on it yet.
- A change of the lead re-announces instances that fall inside the new window (the lead is part of the key).
- An instance deleted (not cancelled) while the daemon was down is never reported withdrawn (the old read
  that knew its subject is gone).
- Graph may give an edited occurrence a new id (unverified); it would then read as gone plus a new instance.
- The announced set keeps 24 h, so an instance moved more than a day ahead and back is announced again.
- While the Mac sleeps nothing runs; after a wake an announcement waits for a fresh read (about 10 s).
- The default (non-immutable) Graph ids are used, matching what Fred's tools show, so an id can change if
  an item moves folders.

- Subscriptions: agents cannot read or change them (S1); an app built before the Swift label draws a
  subscription turn as the generic "Injected context" marker; `kind` filtering is not configurable (every
  event on a matched subject is delivered; only `calendar.starting_soon` exists); a session that
  writes `config.toml` without prompts can change subscriptions (every load is audited); reloads are polled
  every 5 s; an item that waited through two restarts with no read in between is dropped. The live path can
  deliver up to 2 h after the meeting started (the lane's hold; accepted: a late prompt), while a restored
  item is dropped once its meeting started. A reloaded transcript draws user-typed text shaped like the
  element as the daemon's (the same as `pr_notice`). The Jonesy window where a retract arrives after the
  newest message was already written. An action edited while a message waits drops that message and the
  new action is not delivered for that event.
  A store file edited by hand can cause an early or duplicate delivery of a real, still-future instance of
  a subscribed series (its text, ids and times are always rebuilt from the calendar and the current
  config; only timing is affected).

Peer messages (as of 2026-12-07): only messages received by sessions this daemon hosts are seen; sends
are not observed, so traffic from a hosted session to an unhosted one (terminal `claude`, Mother job workers,
Desktop, cloud) is invisible and a loop through such a session is never suspected (the CLI's own guards still
apply). A sender is a focus only by exact verified pid; a relay, a subprocess of a hosted session or a session
that exited reads as outside, and pids can be reused (provenance, not authentication). `hops` and `msg_id` are
sender-reported; a sender that reuses a `msg_id` hides its own repeat from the audit (the subject holds the
sender, so it cannot hide another focus's message). Counters and loop flags are in memory: a restart forgets
them. Peer events carry no id and a repeat is dropped by the peer ledger's own 1024-entry memory, so the hub's
4096-id repeat memory is not spent on them. The CLI's refusals and holds (`[Cross-session delivery
notice]`) are not observed. A suspected loop is audited and logged only: nothing is shown in the app and no
session is told (O1). A peer message sent from a notice turn is not counted toward Jonesy's loop guard (O2).
A coordinator and one worker exchanging six messages each way within fifteen minutes is flagged as a
suspected loop (a false positive by design; the alert is an audit line and a log line only). Engagement is per
focus, not per pair.

Tried on a host (Kobe): job notices through Jonesy, the relay as a source, the authored-PR list as
an observer, and auto-tell for a job's PR. Not yet tried on a host: Perri's queue refreshing from
the plane, PR notices for a PR a focus opened itself, per-event routing of relay reviews, pushes and
checks to a claimed PR (claims, the ledger, self-echo), terminal follow on its lane, and the review
lane (a review request waking Perri), and peer-message observation.

## Host checks

Run on Kobe after merge and install; not part of the job that added the review lane. Preconditions:
`relay_url` and `relay_token` set, Perri enabled, a second GitHub account with write access to a
relay-covered (Carefeed) repository, and a PR there by that account. Evidence: the Perri pane, the Perri
transcript and `~/.nostromo/audit/mother.jsonl`.

- **H1, the queue refreshes from the plane** (flag either way). With the Perri pane on the queue, the other
  account requests the user's review. The PR appears under requested reviews within 10 s. Repeat three
  times at different points of the minute (a 60 s poll would be under 10 s only about one time in six).
  Remove the request: the PR leaves the bucket within 10 s. Optional proof: run nostromd with
  `RUST_LOG=nostromo::data::perri_queue_targeted=debug` and see one targeted line per event and no full
  refresh.
- **H2, a request wakes an idle Perri.** `perri_review_wake = true`, daemon restarted, the `perri` focus
  open, its session idle, its notify mode Wake, the global switch on. Request the review. Within about 40 s
  exactly one turn starts in Perri; the transcript row is a muted `PR` marker reading `Review requested:
  <owner>/<repo>#<n>`, not a user bubble; Perri's message starts with `<nostromo-review-request ` and
  carries no title; the audit has one `review_request_delivered` with `focus: "perri"`, `wake: true`,
  `combined: 1`. Nothing reaches any other focus.
- **H3, no Perri session.** Stop Perri's session, request a review. No session starts and no turn runs; the
  audit has `review_request_held` with `session_not_running`. Start Perri's session and send any message:
  after that turn, one daemon-drawn review-request turn follows. Repeat, but remove the request before
  starting the session: nothing follows the user's turn.
- **H4, removed inside the window.** Request, then remove within 20 s. Nothing is told; no
  `review_request_delivered` line.
- **H5, Perri's review is not news; a re-request is.** After H2, submit the review as the user. No new Perri
  turn. The other account pushes and re-requests: one new turn.
- **H6, the owner side is unchanged.** With `authored_prs_auto_tell = true`, a review on a PR a focus owns
  is told to that focus exactly as before, and not to Perri.

### Fred's calendar monitor

Not yet run. On the chosen host after merge and install. Preconditions: Fred signed in,
`[agents.fred] starting_soon = true`, `starting_soon_lead_minutes = 2` for the test, daemon restarted.
Evidence: `RUST_LOG=nostromo::mother::notices=debug,nostromo::data::calendar_monitor=debug` output (counts
only) and `~/.nostromo/mother-notices.json`.

- **C1** Create a meeting starting in 5 minutes. Within 3 min 10 s after it is 2 minutes out, one
  `calendar_announced` entry appears in the store (hashed instance, start, lead 2). Nothing reaches any
  focus.
- **C2** Restart the daemon before that meeting starts: no second entry, nothing new.
- **C3** Decline (or cancel) another meeting 5 minutes out: no entry for it.
- **C4** Sleep the Mac across a meeting's lead time, wake before it starts: an entry appears within about
  20 s of wake. Repeat waking after it started: no entry.
- **C5** With the switch off (default), the store has no `calendar_announced` key and the debug log shows
  no calendar read.

### Subscriptions

Not yet run. On the chosen host after merge and install. Preconditions: the calendar monitor on
(`[agents.fred] starting_soon = true`, `starting_soon_lead_minutes = 2` for the test), `focus_subscriptions =
true` in `~/Library/Application Support/nostromo/config.toml`, a test series of yours in the calendar and its
`seriesMasterId`, and a subscription for the `teri` focus with a harmless action (`Reply with the word ok and
the instance id {instance_id}`). Evidence: the Teri transcript, `~/.nostromo/audit/mother.jsonl` and
`~/.nostromo/mother-notices.json`.

- **S-H1** Teri open and idle: about 2 minutes before an occurrence, exactly one turn starts in Teri; the row
  is a muted marker reading `Subscription: <name>` (or "Injected context" on an app built without the Swift
  label), not a user bubble, and VoiceOver reads "… Not typed by you."; the same on iOS; the message has the
  element, the standing instruction and the advisory, and no title; audit `subscription_delivered` with
  focus `teri`, `combined: 1`.
- **S-H2** Teri's session stopped: no session starts, `subscription_held` `session_not_running`; send any
  message to Teri: one subscription turn follows it.
- **S-H3** Change the action in `~/Library/Application Support/nostromo/config.toml` while the daemon runs:
  within 10 s `subscriptions_loaded` is audited; the next occurrence carries the new action. Remove the
  subscription: nothing more is told.
- **S-H4** Decline the next occurrence before its lead: nothing is told.
- **S-H5** Put `{title}` in the action: the daemon log warns about `subscriptions[0].action`, nothing is
  told.
- **S-H6** `focus_subscriptions = false` (restart): nothing is told, no `subscription_focuses` key in the
  store.

- **S-H7** The live host, unchanged config (one subscription, a single `series_id`). After the install
  restart the stand-up fires as before: one `subscription_delivered` for `teri` at the next occurrence,
  message bytes as before. If that `series_id` is the new series there is no `subscription_quiet` line; if it
  is still the old (ended) one, expect exactly one `subscription_quiet` with `case: "past_only"` within
  about a minute of start (the first series read), and nothing more that run.
- **S-H8** Change the selector to `series_ids = ["<old>", "<new>"]` while the daemon runs. Within about 5 s
  there is one `subscriptions_loaded` (it applies on the first poll) and no quiet line for this definition.
  The next occurrence of the new series is delivered.
- **S-H9** Put a deliberately wrong (but well-formed) id in a test subscription. Within about a minute there
  is one `subscription_quiet` with `case: "none"`, and the log line names `config_index` and the focus only
  (grep the log for the id: no match).
- **S-H10** Remove the old id, leaving `series_ids = ["<new>"]`. It applies about 5 to 10 s after the save
  (two identical reads). Nothing waiting for the new series is taken back.

### Peer messages

Not yet run. On a host after merge and install. Preconditions: `observe_peer_messages = true` in `config.toml`,
daemon restarted, two focuses A and B open with idle sessions. Evidence: `~/.nostromo/audit/mother.jsonl`,
`~/.nostromo/mother-notices.json`, the daemon log.

- **P-H1 identity.** In A: "send B the message ping 1". One `peer_message_observed` with `focus` B,
  `from_focus` A, `began_turn: true`, `sender_turn: "user"`. If `from_focus` is missing, the live line lacks
  `verifiedPeerPid`: record it on the PR and stop (the rule cannot trip without it).
- **P-H2 mid-turn.** Give B a long task, then send from A: `began_turn: false`.
- **P-H3 outside.** From a terminal `claude` session (not hosted) send to B: a line with no `from_focus`.
- **P-H4 loop.** Ask A and B to count to 20 by messaging each other with no user input. After 6 each way one
  `peer_loop_suspected` `["A","B"]` and one log line; no daemon-written turn appears in either transcript.
  Type anything in A: `peer_loop_cleared` `user_turn` for A. Stop both sessions afterwards (cost).
- **P-H5 privacy.** `grep` the audit file, the store and the daemon log for the ping text: nothing.
- **P-H6 flag off.** Restart with the flag off and repeat P-H1: no `peer_*` audit line; store bytes unchanged.
