---
node_id: distribution-app-store-and-homebrew
title: "Let someone who is not the operator install Nostromo, pair a phone, and trust it"
grain: goal
status: framing
parent_id: null
plan_docs: [".claude/plans/distribution-index.md"]
created: 2026-12-19
updated: 2026-12-19
---
# PRD: Let someone who is not the operator install Nostromo, pair a phone, and trust it

**Author:** Ada
**Status:** Decisions settled 2026-12-19. The operator settled D1–D7 exactly as recommended (D6 with a sequencing note: the push relay is its own later slice). Archie's plans: `.claude/plans/distribution-index.md`.
**Surface:** the App Store listing and review, the iPhone and iPad app (then Watch and TV) as a stranger first meets it, the Mac app and daemon as installed and updated from outside the operator's build tree, the public repository as a stranger reads it.
**Builds on:** `docs/prds/daemon-pairing-flow.md` (pairing), `docs/prds/push-relay.md` (superseded: the daemon now sends to Apple directly), `docs/prds/update-nostromo-and-graceful-restart.md` (updating from inside Nostromo), `docs/testflight.md` (the existing upload path), `docs/operator-app-trust.md` (the operator pin).

> Two tracks that ship together as one product. **Track A**: the iOS apps pass
> App Review and make sense to a stranger with no Mac in reach. **Track B**: the
> Mac app and its daemon install, update and uninstall like an ordinary,
> trusted Mac app, without the source tree. Criteria marked **ambitious bet**
> are wanted as written; flagged, not softened.

---

## Problem

Nostromo has exactly one user who can run it. The Mac app and daemon exist
only as something built from a checkout with `make`, signed by whatever
identity is on the build machine, and registered with launchd by a Makefile
target. The iOS app reaches TestFlight through a script that exports with the
Xcode account signed in on the operator's Mac, and only the operator's own
devices install it. Nobody else can install any part of it without cloning the
repository, installing a toolchain and reading the Makefile.

The iOS app also cannot survive contact with App Review today. It is a remote
client for a daemon on the user's own Mac. A reviewer has no such Mac, so
first launch shows a pairing screen with nothing to pair to, and the app does
nothing else. That is a near-certain rejection under 4.2 (minimum
functionality) or 2.1 (app completeness), and the reviewer may additionally read
"runs shell commands and agent sessions on a remote machine" as 2.5.2 (executing
downloaded code). Several surfaces (Slack, mail, calendar, the GitHub review
queue) are shaped around one person's work accounts and would confuse or alarm
a stranger. And the public repository still carries traces of one person's
setup.

Separately, on the Mac, every rebuild that changes the signing identity makes
macOS forget that the user trusted the app and daemon with their Keychain
items, so each upgrade re-prompts for Keychain access. A stranger who sees
"nostromd wants to use your confidential information" after every update will
reasonably uninstall.

## Audience

- **The App Reviewer.** Has the iPhone or iPad build, a reviewer-notes field, a
  few minutes, no Mac running Nostromo, no Claude account, no VPN. Decides in
  one sitting whether the app does something, whether it is honest about what it
  does, and whether it executes code it downloaded.
- **The early adopter developer ("Dana").** Already runs Claude Code daily on a
  Mac, has Homebrew, reads the README before installing. Finds Nostromo through
  a link or the App Store. Installs on a weekday evening at the desk, laptop
  open and phone in hand. Wants: install, pair the phone, see a session on the
  phone within ten minutes. Will give up at the first Gatekeeper warning, the
  first unexplained Keychain prompt or the first "build from source" step.
- **The phone-first evaluator ("Sam").** Sees the App Store listing on the phone
  first, has no Mac session open, installs out of curiosity on the train. Needs
  to understand in under a minute what the app is for and that it needs a Mac,
  and needs something to look at before they are home.
- **The operator.** Still the heaviest user. Must not lose any capability he has
  today because a public build exists, and must not have to maintain two
  products by hand.
- **The beta tester.** Invited through TestFlight external testing before any
  public listing. Tolerates rough edges; reports them. The stepping stone that
  proves Track A and Track B before strangers arrive.

## User stories

1. As the reviewer, I open the app, tap "Try the demo", and can move through
   sessions, approvals, a terminal transcript and the review queue with sample
   data. I never need a Mac, an account or a network service.
2. As Sam, the App Store listing and the first screen tell me in one sentence
   that Nostromo is a remote for Claude Code sessions on my own Mac, and how to
   get the Mac half.
3. As Dana, I run one Homebrew command, open the Mac app, and it gets the daemon
   running and offers to pair a phone without my touching launchd, a terminal
   or a config file.
4. As Dana, I scan the pairing code with the phone and see my Mac's sessions.
5. As Dana, the Mac app updates itself (or tells me `brew upgrade` will), and
   after the update I am not asked about Keychain access again and my paired
   phone still works.
6. As Dana, I uninstall and nothing of Nostromo keeps running: no launch agent,
   no listening port, no login item.
7. As Dana, I can see before installing what data leaves my Mac, and to whom.
8. As the operator, my own build keeps Slack, mail, calendar and the review
   queue exactly as they work today.
9. As a beta tester, I get builds through TestFlight and the Mac half through
   the same Homebrew path Dana will use.

## The experience

### Track A: the iOS apps as a stranger and a reviewer meet them

**First launch.** The app opens to a welcome screen, not a pairing sheet. One
sentence says what Nostromo is ("Watch and steer the Claude Code sessions
running on your Mac"). Two actions: **Pair with my Mac** and **Try the demo**.
A line under them says the Mac half is free and where to get it (a short URL,
not a command). No permission prompt fires on first launch; camera, local
network and Face ID are asked for only at the moment they are used, with the
existing plain-language usage strings.

**Demo mode.** Tapping **Try the demo** opens the full app populated with
canned, plausible, obviously fictional data: a few sessions in different states
(one working, one waiting for an approval, one finished), an approval the user
can approve or deny, a terminal transcript that scrolls, a review queue with
sample pull requests from a fictional repository, a Mother job list. Every
action responds as it would against a real daemon, and the result persists
for the rest of the demo session (approve the approval and it is gone; it comes
back when the demo restarts). A persistent, unmissable banner reads "Demo: sample
data, nothing is connected" with an **Exit demo** action. The demo needs no
network at all: it works in airplane mode. Nothing typed in the demo leaves the
device. The demo never shows a real person's name, a real company, a real
repository or a real host.

**Pairing for real.** Unchanged from `daemon-pairing-flow.md`, with one
addition: if the user opens pairing and there is no Mac to pair with, the screen
says what to install on the Mac and offers the demo again. Exiting the demo and
pairing leaves no demo data behind.

**What a public user sees of work-account features.** In a public build, a
surface that only makes sense for one person's work accounts is absent, not
greyed out. Specifically: Slack, mail and calendar (Fred) and the curated GitHub
review queue (Perri) appear only if the paired daemon reports them as
configured. A fresh public install of the Mac half reports none of them, so a
public user sees sessions, terminals, approvals, Mother, focuses and
notifications, and nothing that names a service they never connected. The
operator's daemon reports them all, so his phone is unchanged (story 8). Copy
throughout the app names no employer, colleague, host or tenant.

**Watch and TV.** Ship later in the same App Store record, as companions to the
iPhone app. Each has its own demo path driven from the phone's demo state (a
Watch paired to a phone in demo shows demo data with the same banner).

**Notifications.** A public user who pairs a phone gets the same notifications
the operator gets (approval needed, decision waiting, job stopped) without
creating any Apple developer account or uploading any key. See D6: this is
an **ambitious bet**, because today only the operator's daemon can reach Apple
Push.

**The App Store record.** A listing that a reviewer and Sam can both read:
- Name, subtitle and description say "remote for your own Mac" in the first
  line; the description says plainly that a free Mac companion is required for
  anything beyond the demo.
- Screenshots for every required iPhone and iPad size, taken from demo mode
  (so they are reproducible and contain only fictional data), showing sessions,
  an approval, a terminal and the welcome screen.
- A privacy policy at a stable public URL. A privacy nutrition label that
  matches what the app actually sends (D7).
- Age rating answered honestly: no user-generated content shared with other
  users, unrestricted web access answered as it applies to a terminal relay
  (expected outcome: 4+ or 12+, never 17+ by accident).
- Export compliance answered once, in the app's declarations, so each build
  uploads with no manual export question: the app uses standard encryption
  (TLS to the user's own Mac, Secure Enclave keys for device signing) and no
  proprietary cryptography, which qualifies for the standard exemption.
- Reviewer notes, kept in the repository as the source of truth and pasted per
  submission, that say: what the app is; that the demo is on the first screen;
  that the app executes no downloaded code, and that the terminal and sessions
  display and relay input to a machine the user owns and paired explicitly,
  like an SSH client or a remote-desktop app; that no account or login exists;
  and a contact for the reviewer.

**TestFlight external beta first.** Before any public listing, the same build
goes to an external TestFlight group. External testing passes Beta App Review,
which is the first real reading of the demo and reviewer notes. The public
submission happens only after a beta build has passed that review with no
open issue.

### Track B: the Mac half, outside the Mac App Store

The Mac app and the daemon cannot be sandboxed (they run shells, pseudo-terminals,
Claude sessions and a login service), so they are not in the Mac App Store. They
ship signed with a Developer ID and notarized, so Gatekeeper opens them with no
warning and no right-click-Open workaround.

**Install.** Dana runs one command: `brew install --cask nostromo` (with a
`brew tap` line first if D3 lands on a tap). Homebrew puts the Mac app in
Applications. The daemon comes with the app, not as a separate install, so
there is one thing to install and one version to reason about. Dana opens the
app. First run:

1. A welcome window says what the daemon is, that it runs in the background
   while Dana is logged in, and what it will listen on (this Mac only, plus
   paired devices). One button: **Start Nostromo**.
2. macOS shows its standard "allow in the background" approval for a login
   item from a named, verified developer. Nostromo says what to do if Dana
   declines, and offers to try again.
3. The app shows the daemon running, its version, and **Pair a Phone…**, which
   opens the existing pairing window.
4. If Claude Code is not installed or not signed in, the app says so with the
   one thing to do about it, and everything else still works.

Nothing in that path asks for a terminal, a config file or a Keychain password.

**Update.** The Mac app checks for updates on its own and offers them with
release notes; Dana accepts and the app and daemon update together, using the
graceful restart from `update-nostromo-and-graceful-restart.md` (work in flight
is drained or reported, not silently killed). A user who installed through
Homebrew can equally run `brew upgrade`; both paths end in the same installed
state and neither fights the other. After any update:
- no Keychain prompt appears for items the previous version was allowed to use;
- no "allow in the background" prompt appears again;
- paired phones reconnect with no re-pairing.

**Uninstall.** `brew uninstall --cask nostromo` (and `--zap` for data), or a
**Uninstall Nostromo…** item in the app, stops the daemon, removes the login
item, and leaves no Nostromo process running and nothing listening. `--zap`
also removes settings, pairing records and logs; plain uninstall keeps them so
a reinstall picks up where it left off. Paired phones show "your Mac is no
longer running Nostromo" rather than spinning.

**The operator's own build.** Building from source with `make` keeps working.
The from-source build and the distributed build can be told apart from the
outside (the app's About and the daemon's version both say which), and
installing one over the other is either clean or refused with a message,
never a half-installed mix.

### The public-repository hygiene pass

Before the first external TestFlight invite, a stranger reading the repository
(code, docs, PRDs, plans, commit messages on the default branch, issue
templates, sample config) finds no real host names, session names, tenant
identifiers, key identifiers, employer names, colleague names or quoted operator
messages. Placeholders replace them. Identifiers a user sees in shipped
artifacts (bundle identifiers, the launch agent label, the background-item name
in System Settings, log subsystem names) are product names, not a person's.
History that already contains such material is assessed separately (see Risks);
this pass covers what a reader sees on the default branch from now on.

## Acceptance criteria

### Track A

- A1. A fresh install with no daemon anywhere on the network shows the welcome
  screen with **Pair with my Mac** and **Try the demo**; no system permission
  prompt appears before the user taps something that needs it.
- A2. With the device in airplane mode, **Try the demo** opens a populated app:
  at least two sessions in different states, one pending approval, one terminal
  transcript, one review-queue item and one Mother job.
- A3. In demo mode, approving or denying the sample approval removes it from the
  list for the rest of that demo session; restarting the demo restores it.
- A4. In demo mode, a banner identifying sample data is visible on every
  screen, and **Exit demo** returns to the welcome screen.
- A5. No network request leaves the device while in demo mode (observable with
  a proxy or the network inspector).
- A6. After exiting the demo and pairing a real Mac, no demo session, approval
  or job appears anywhere in the app.
- A7. Every string and image shown in demo mode and in the App Store
  screenshots is fictional: a scan for the names on the hygiene deny-list finds
  none.
- A8. Paired to a daemon that reports no Slack, mail, calendar or review-queue
  configuration, the app shows no tab, row, setting, notification category or
  copy that names any of them.
- A9. Paired to a daemon that reports them configured (the operator's), every
  one of those surfaces behaves as it does today.
- A10. Uploading a build requires no manual export-compliance answer in App
  Store Connect.
- A11. Every permission the app can request has a usage string that names
  what the user is doing at that moment, and no permission is requested that
  the app never uses.
- A12. The privacy nutrition label and the privacy policy agree with each other
  and with what the app sends, verified by running a paired session through a
  proxy and listing every destination: the user's own Mac, Apple Push, and
  nothing else unless D6/D7 add one by name.
- A13. A build passes external TestFlight Beta App Review with the reviewer
  notes as written in the repository, before any App Store submission.
- A14. The iPhone and iPad app passes App Review on first or second submission
  with no 4.2, 2.1 or 2.5.2 rejection left unresolved. **Ambitious bet:** the
  whole of Track A exists to make this first-pass, and it is the one criterion
  that proves the demo and notes work.
- A15. A public user who pairs a phone receives an "approval needed"
  notification while the app is suspended, without holding any Apple
  credential of their own. **Ambitious bet:** see D6; without it the phone
  is a dashboard you must remember to open, which is most of what made the
  operator want push in the first place.
- A16. Watch and TV builds, when they ship, each show demo data with the demo
  banner when the phone is in demo mode, and pass review as part of the same
  app record.

### Track B

- B1. On a Mac that has never had Nostromo, the documented install command
  followed by opening the app reaches "daemon running, Pair a Phone…" with no
  terminal step beyond that command, no Gatekeeper warning and no Keychain
  password prompt.
- B2. The app and the daemon each pass Gatekeeper assessment as notarized,
  Developer ID-signed software (checkable with the system's own assessment
  tool on a downloaded copy).
- B3. From first opening the app to a phone showing the Mac's sessions takes a
  new user under 10 minutes, measured with three people who have not seen
  Nostromo. **Ambitious bet:** this is the number that decides whether anyone
  stays.
- B4. If the user declines the background-item approval, the app says the
  daemon is not running, why, and how to allow it; it does not loop on the
  system prompt.
- B5. After an in-app update and after a `brew upgrade`, no Keychain access
  prompt appears for items the previous version was granted, no
  background-item approval reappears, and every previously paired device
  reconnects without re-pairing.
- B6. An update never leaves the app and daemon on different versions once the
  update reports done; the app shows both versions and they match.
- B7. An update started while a session is running either waits for it,
  reports what it interrupted, or asks; it never ends a session silently
  (the rule from `update-nostromo-and-graceful-restart.md`).
- B8. After uninstall, no Nostromo process is running, no Nostromo login or
  background item is listed in System Settings, and no port the daemon used is
  listening. After `--zap`, no Nostromo settings, pairing records or logs
  remain in the user's Library.
- B9. A paired phone whose Mac has uninstalled Nostromo shows a clear
  "not running on this Mac" state within one connection attempt.
- B10. Installing the distributed build over a from-source build (and the
  reverse) ends in exactly one working install, or stops with a message
  saying which build is present and what to do.
- B11. The app's About window and the daemon's version output both state the
  version and whether the build is distributed or from source.
- B12. The update feed, the cask and the notarized download all point at the
  same version within one hour of a release.

### Repository hygiene

- H1. A scan of the default branch against a maintained deny-list (host names,
  session names, tenant ids, key ids, employer and colleague names, personal
  identifiers) returns no matches, and that scan fails a pull request that
  would introduce one.
- H2. The repository has a LICENSE, a README a stranger can install from
  (pointing at the cask and the App Store, not at `make`), a privacy policy, a
  security contact, and a short "how to report a bug" path.
- H3. Bundle identifiers, the launch agent label, the background-item name and
  the log subsystem a user can see contain no personal or employer name.

## In scope

- iPhone and iPad App Store readiness: welcome screen, demo mode, reviewer
  notes, listing copy, screenshots, privacy policy, nutrition label, export
  compliance declaration, age rating, usage strings.
- External TestFlight as the gate before public submission.
- Hiding work-account surfaces when the paired daemon does not report them.
- Watch and TV as later companions in the same app record.
- Developer ID signing and notarization of the Mac app and daemon, a Homebrew
  cask, first-run daemon start and login registration, in-app and Homebrew
  updates, uninstall, stable signing so Keychain and background approval
  survive upgrades, first-run pairing from the Mac.
- The public-repository hygiene pass and the guard that keeps it clean.
- Moving the TestFlight export off "whatever Xcode account is signed in" to a
  release identity anyone on the release path can reproduce (the observable
  part: a release can be cut from a clean machine with documented
  credentials, and the uploaded build is attributed to the team, not a person).

## Out of scope

- The Mac App Store. The Mac half cannot be sandboxed; revisiting that is a
  separate product question.
- A Linux daemon package. The daemon runs on Linux today for the operator; a
  public Linux install path is a later PRD.
- Accounts, sign-in, a hosted Nostromo server, or any cloud copy of sessions.
  The phone talks to the user's own Mac. (D6 may add a stateless push relay;
  it holds no session content.)
- Paid tiers, in-app purchase, subscriptions.
- Generic Slack, mail, calendar or GitHub integrations for public users. This
  PRD hides the operator-shaped ones; making them configurable for anyone is
  its own PRD.
- Android, Windows, a web client.
- Reaching the Mac from outside the home or office network for public users
  (VPN or tunnel setup). Documented as the user's job for v1.
- Rewriting git history. See Risks.

## Decisions (settled 2026-12-19)

The operator settled all seven on 2026-12-19, each exactly as recommended below:

- **D1 settled:** public App Store product, reached through external TestFlight first.
- **D2 settled:** "as is, best effort", one channel (GitHub Issues), no email support, no response-time promise.
- **D3 settled:** own Homebrew tap first; homebrew-cask core later, with the tap kept as an alias.
- **D4 settled:** Apache-2.0 for the code, with the name and icon reserved.
- **D5 settled:** in-app, offline demo with canned data. No hosted demo daemon.
- **D6 settled:** a minimal, stateless push relay, **as its own later slice**. The first external TestFlight ships
  without it, or with the tester's own push key. Until the relay ships, the listing and the beta notes say plainly
  that public users get no notifications. A15 is deferred to that slice, not dropped.
- **D7 settled:** no telemetry. The nutrition label reads "Data not collected" (plus the device push token once the
  relay exists, declared as such).

The recommendations as Ada wrote them, kept for the reasoning:

- **D1. Public App Store product, or wider TestFlight only?** Recommendation:
  **public product, reached through external TestFlight first.** TestFlight
  caps at 10,000 testers, builds expire after 90 days and every tester needs an
  invite; it is a beta, not a way to ship. Plan for public, use external
  TestFlight as slice 1, and let the beta decide the date, not the direction.
- **D2. Support burden: what does the operator promise?** Recommendation:
  **"as is, best effort", stated in the README, the listing and the app's About.**
  One channel (GitHub Issues), no email support, no response-time promise, a
  bug template that asks for versions and the doctor output. Revisit only if
  volume makes issues unmanageable.
- **D3. Homebrew: own tap, or homebrew-cask core?** Recommendation:
  **own tap first, core later.** A tap ships on day one with no notability bar
  and lets releases go out on the operator's schedule. Submit to core once the
  project meets its popularity threshold and the cask has been stable for a few
  releases; keep the tap as an alias.
- **D4. Licensing.** Recommendation: **a permissive licence (MIT or Apache-2.0)
  for the code, with the name and icon reserved.** The repository is already
  public and depends on goodwill; a copyleft licence adds friction for the
  developer audience with no clear gain. Apache-2.0 if a patent grant matters
  to the operator, otherwise MIT. The App Store binary ships under Apple's
  standard EULA.
- **D5. Demo: in-app, or a hosted demo daemon?** Recommendation: **in-app,
  offline, canned data.** It works in airplane mode, has no server to keep up,
  cannot leak anything, and is exactly what the reviewer needs. A hosted daemon
  is a public shell-running service on the operator's dime; no.
- **D6. Notifications for public users.** Today the daemon sends to Apple with
  the operator's own push credential, which cannot be handed to strangers.
  Recommendation: **ship a minimal, stateless push relay operated for the app**
  that forwards a fixed-vocabulary, content-free notification (the same
  vocabulary as today) and stores nothing. This is A15's ambitious bet. If the
  operator will not run a public service, the fallback is "no notifications
  for public users in v1, said plainly in the listing", which I would accept
  only for the TestFlight beta.
- **D7. Telemetry.** Recommendation: **none.** No analytics, no crash reporting
  beyond what Apple collects when the user has opted in to share with
  developers. The nutrition label then reads "Data not collected" (except the
  device push token if D6's relay exists, declared as such). That is the
  strongest possible trust statement for an app that relays a terminal, and it
  costs nothing the operator uses today.

## Phasing

- **Slice 0: hygiene and identity.** The repository hygiene pass with its
  guard (H1–H3); licence, README, privacy policy and security contact; product
  identifiers; a release identity for both TestFlight and Developer ID that
  does not depend on whose Xcode is signed in. Nothing ships to strangers yet.
- **Slice 1: Mac half for beta testers.** Developer ID signing, notarization,
  the tap and cask with the bundled daemon, first-run start and pairing,
  uninstall, stable signing (B1, B2, B4, B5 for `brew upgrade`, B8–B11).
- **Slice 2: iOS for external TestFlight.** Welcome screen, demo mode,
  work-account surfaces hidden by capability, usage strings, export declaration,
  reviewer notes (A1–A13). External TestFlight opens with slices 1 and 2
  together, so testers can do the whole path.
- **Slice 3: in-app update for the Mac half** (B5 in-app, B6, B7, B12), joined
  to the graceful restart work.
- **Slice 4: public App Store submission** for iPhone and iPad (A14), plus
  notifications for public users if D6 lands on the relay (A15).
- **Slice 5: Watch, then TV**, in the same app record (A16).

## Product risks

- **Rejection under 2.5.2 or 4.2 despite the demo.** A reviewer who sees a
  terminal may still read it as executing code. Mitigation is in the
  experience: the demo makes the app do something by itself, and the notes
  frame it as a remote for the user's own machine, the way SSH and
  remote-desktop apps are already on the store. Budget for one rejection and
  an appeal.
- **Demo drift.** If the demo is a separate path that rots, it will fail the
  second review, not the first. The demo must exercise the same screens real
  data does.
- **The phone is useless away from home.** Without a VPN or tunnel, a public
  user's phone reaches the Mac only on the same network. Users will read that
  as broken. The listing and first-run must say so before they install.
- **Security perception.** Nostromo lets a phone send input to shells on a Mac.
  One bad report ("app lets anyone run commands on your Mac") outweighs a
  hundred installs. Pairing, device revoke and the Face ID send gate must be
  front and centre in the README and listing.
- **Support load lands on one person.** A public listing invites reviews and
  issues from people the operator never meant to serve. D2 must be stated
  before launch, not after the first one-star review.
- **Operator regression.** Hiding work surfaces by capability could hide them
  from the operator if his daemon misreports. A9 exists for this; it must be
  tested against the operator's real configuration before every public
  release.
- **History leaks.** The hygiene pass cleans the default branch going forward.
  Past commits and closed pull requests in a public repository may already
  contain material that should not be public. Rewriting public history breaks
  every clone and fork, and cannot recall what was already copied. The
  operator should decide separately whether anything in history warrants
  rotation (for keys) or a history rewrite; this PRD does not do either.
- **Dependency on Claude Code.** Nostromo is only useful to people who run
  Claude Code. Changes in that tool's behaviour or terms can break the product
  for every public user at once, with no warning to the operator.
