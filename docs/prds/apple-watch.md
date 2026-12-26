---
node_id: apple-watch
title: "Nostromo on Apple Watch: be told, see what needs you, and approve from the wrist"
grain: goal
status: done
parent_id: null
plan_docs: [".claude/plans/apple-watch-b-1-daemon-fixup.md", ".claude/plans/apple-watch-d-1-daemon-fixup.md", ".claude/plans/apple-watch-index.md", ".claude/plans/watch-b-app-r-phone-relay.md", ".claude/plans/watch-index.md"]
created: 2026-11-30
updated: 2026-12-07
---
# PRD: Nostromo on Apple Watch: be told, see what needs you, and approve from the wrist

**Author:** Ada
**Status:** Draft, revised 2026-12-07 (first draft 2026-12-03). Decisions open (see "Decisions for the operator"); decisions 1–5 block Archie.
**Source:** the operator, 2026-12-03: "…and Apple Watch (maybe approval prompts surface there too?)". Then, 2026-12-07: "Does one of our jobs request approvals on my watch? I think this would mostly be via the phone but I want my watch to be an approving/notifying device." He confirmed: revise the PRD with approving on the wrist as a first-class slice.
**Builds on:** `docs/prds/device-approvals.md` and its "Operator decisions, 2026-12-05" (D2 reversed; decision 7 sets the first watch slice); `docs/device-approvals.md` (the as-built rule, wire, digest and Deny-only table); `docs/device-sharing.md` (which sessions a device may see); `docs/prds/device-chat-and-perri-review.md` (the Act tier, R1–R8); `.claude/notes/2026-11-30-device-act-tier-decisions-d1-d8.md`; `docs/prds/push-relay.md`, `docs/push-enrichment.md`; `docs/prds/daemon-pairing-flow.md`; `.claude/wip/hudson/ios-ux-review.md`.
**Surface:** Apple Watch (mirrored notifications, a watch app, a complication); the iPhone app as the watch's companion; each Mac's device admin and Device activity.

> Four slices, each shippable alone: (A) notifications on the wrist,
> approvals included, almost no build; (B) a read-only watch app and
> complication, with the watch paired as its own device; (C) answering a
> single-choice question; (D) approving a short request. **Recommended
> order: A, B, D, C.** D reuses the approval wire that is already built and
> is what the operator asked for. Criteria marked **ambitious bet** are
> wanted as written; they are flagged, not softened.

---

## Problem

When a session stalls on an approval, the operator learns of it only when he next opens the phone app. A held request times out on the Mac after 15 minutes and the step is lost. Often the phone is in a pocket or across the room; the watch is on his wrist all day.

Approvals from the phone now exist. They still need the phone in hand: find it, unlock it, open the app, find the focus. For a short request ("Cody wants to run Bash: `npm test`") that is a lot of ceremony for a yes or no he could judge in three seconds.

The wrist is a dead end today. There is no watch app. Whether a phone notification reaches the watch depends on rules nobody has checked against Nostromo. Even when it does, he cannot see how many things wait, and cannot answer anything.

## Audience

One operator. An iPhone on the Act tier; Macs on three hosts (Tokyo the primary, Sendai and Kobe personal satellites). The watch moments:

- **At home, away from the desk** (kitchen, school run, the gym). The phone is in a pocket or on a counter. A session on Kobe asks to run a test. He wants a buzz, a glance, and a yes or no.
- **On the commuter train**, phone locked in a pocket. Notifications land on the watch because the phone is locked.
- **In a meeting or with family**, wrist visible to people beside him. He wants a buzz he can judge without the screen naming his work.

He glances; he does not read. Anything over a few lines on a 40 mm screen will not be read carefully. He will not forgive an Allow sent by a brushed sleeve, a double tap, or a reflex.

## Today (read from `main` at `ce72e11e`, 2026-12-07)

- **No watch app.** The iOS app has one extension (Notification Service). The device kinds the primary knows are iPhone, iPad and satellite Mac.
- **Approvals from devices, slice 1, are built and installed** (#664, #679 daemon; #671 Mac; #670, #673 phone). On a focus the device can already send to, with the Mac's "Approvals from devices" switch on (off by default; turned on only by a person's click on that Mac), the phone shows a card with the exact text, the working folder and any extra settings, never truncated. Allow stays off until the end of the text has been on screen for one continuous second. **Allow once** asks Face ID every time; **Deny** rides the open Act session. The phone signs a digest it recomputes from what it drew, with the request's nonce; an answer not delivered within 60 s expires. First answer wins; the loser is told who answered. The daemon marks some requests Deny-only and the card says why: too long (over 4,000 characters or 80 lines), hidden characters, something that looks like a secret, a write to Claude's or Nostromo's own settings, a request that must stay on the host, a remote or production command. No device can ever send "this session", "always allow", Deny with a note, or a batch answer. The Mac shows "Allowed from <device> · <time>".
- **Built for the watch already, unused:** the daemon decides Deny-only per device kind, so a watch can have tighter limits. Today it returns "too long" for every watch request (no watch cards). The Mac's "Allowed from <device>" uses the device's own name, so "Allowed from Apple Watch" needs no Mac change.
- **Session sharing is built.** A device sees a session only when the Mac's sharing rule says so; work hosts, protected repositories and transcripts-off focuses never reach a device.
- **The phone changed today** (#675, #677, #678): teal accent, honest connection state, "Sessions" naming, and the Queue tab's badge now counts its "Needs you" rows, pending approvals included. In flight (#681): "Next: 2 of 3" on waiting approvals, haptics on the card, host names in "Answer it on <host>".
- **What pushes.** Mother, Decision, Review and Summary, with no category and no action buttons. A separate plan, running now, adds the **Approval** push (device-approvals slice 2): "Approval · kobe", body "A session is waiting for approval" or "3 approvals waiting", never the command, path or focus name; time-sensitive; one per host, sounding at most once every 2 minutes; tapping it opens the oldest pending card on that host. The relay's deployment is the operator's step.
- **The read-only tier is called "Watch"** in the apps ("Tier: Watch"). That collides with Apple Watch.

## Platform facts this PRD relies on (checked 2026-12-07 against Apple's documentation)

- **Where a notification shows.** iPhone unlocked: on the iPhone. iPhone locked or asleep: on the watch, unless the watch is locked. (Apple Support, "Notifications on your Apple Watch".) The watch mirrors the phone's notification settings for the app by default.
- **Action buttons and double tap.** An iPhone notification's category actions appear on the watch. On Series 9 / Ultra 2 and later, **a double tap while viewing a notification invokes its first non-destructive action** (UserNotifications, "Declaring your actionable notification types"). So any non-destructive action on an approval notification would be one double tap away. In an app, a double tap fires the one control marked as the scene's primary action, if it is on screen; otherwise it scrolls lists and scroll views a page at a time (watchOS 11+, "Enabling double tap").
- **Networking.** Watch apps may use HTTP(S) through `URLSession`. **WebSockets and every other low-level connection are blocked** for ordinary apps (TN3135, updated 2026-07-16); the simulator does not enforce this. A watch request goes, in order, through the paired iPhone over Bluetooth, else a known Wi-Fi network, else the watch's own cellular link ("Keeping your watchOS app's content up to date"). The daemon speaks WebSocket. The watch cannot hold the phone's connection.
- **Presence.** LocalAuthentication's wrist-detection policy (watchOS 9+) **fails if the passcode was not set or entered, or if the watch has detected its removal from the wrist since**. It does not prompt.
- **Keys.** CryptoKit's Secure Enclave is available on watchOS 6+, P-256 signing keys only, created inside the enclave and never exported. Apple's Platform Security guide: **every Apple Watch from Series 1 has a Secure Enclave**, so every watch that runs a current watchOS has one. Keychain items kept "only while a passcode is set" are deleted when the passcode is turned off (checked 2026-12-03). Unpairing a watch erases it.
- **Complications and refresh.** Complications are WidgetKit widgets; on many faces the system tints them, so colour cannot carry meaning alone. A widget's budget is typically **40–70 reloads a day** for one he looks at often. WidgetKit push updates exist and are **also budgeted and delivered opportunistically**. Background refresh tasks are strictly limited; a watch app with a complication on the active face gets priority.
- **Supported watches.** watchOS 26 runs on Series 6 and later, SE (2nd generation) and later, and every Ultra. The smallest screen among them is **40 mm** (SE, Series 6). This PRD designs for 40 mm; which watchOS is the minimum is Archie's.

**Not verified, and Archie's to demonstrate on a real watch:** whether a watch request proxied through the phone travels inside the phone's VPN (matters off the home network); whether the app can tell that Wrist Detection is switched off (see "Presence"); whether a watch key can be bound so the enclave itself refuses to sign unless the watch is on the wrist and unlocked, or the app must enforce it (as Face ID per Allow is app-enforced on the phone today); whether an approval notification shown on the watch stays in the phone's Notification Center so a later tap on the phone still opens the card.

---

## The experience

### Slice A: notifications on the wrist, approvals included

With the phone locked and the watch on, every Nostromo notification arrives on the watch as it would on the phone: one haptic, the app and the title on the short look ("Approval · kobe", "Decision · sendai · nostromo"), the body and subtitle on the long look. A resolved item's silent replacement replaces the wrist copy with no haptic.

What the wrist changes for every kind:

- **The short look names the kind and the host.** Those two facts decide "now or later". On a 40 mm watch the repository may truncate; kind and host may not.
- **The long look shows no more than the phone shows.** There is no separate wrist switch (the phone cannot know where a notification will land). The operator's lever for a visible wrist is the watch's own setting that shows details only after a tap; the phone's notification settings say so in one line.
- **Every notification carries a category naming its kind** (mother, decision, review, summary, approval), and **no category defines an action.** That is what makes a double tap harmless: with no action, there is nothing for it to invoke.

What slice A needs beyond the approval push, for approvals specifically:

- **An "approval" category with no actions, ever.** Not Deny, not "Open", not "Remind me". Even a harmless action becomes the double-tap target.
- **The wrist shows only what the push carries:** "Approval · kobe", "A session is waiting for approval" or "3 approvals waiting", and, for a personal host with "Show full details" on, "Cody wants to run Bash". Never the command, path, working folder or focus name. Nothing on the watch fetches the card's text into a notification view, now or after the watch app exists. Request text appears only inside the app, behind the presence check.
- **Time-sensitive** (an unanswered request costs the step in 15 minutes), and coalesced per host as on the phone, so a burst buzzes once.
- **Where a tap leads.** Before slice D, the wrist cannot answer; the notification tells him to reach for the phone, where the same notification opens the card. Once the watch app exists, tapping the notification on the watch opens the watch app on the oldest pending card for that host.

Most of slice A is a check on a real watch plus the category, not a build.

### Slice B: a watch app that shows state (read-only), paired as its own device

**Pairing.** "Add Apple Watch" in the iPhone app's Devices settings pairs the watch as **its own device**: its own token, its own row on each Mac's Devices list ("Apple Watch", kind, last seen, tier), read-only like every new device. The phone's token never leaves the phone. No QR code: the watch has no camera. Fallback when the phone is not to hand: the Mac's pairing code, typed on the watch.

**The complication** (and the same widget in the Smart Stack) answers one question: does anything need me, and how badly?

- It shows **the same number as the phone's Queue badge** ("Needs you", pending approvals included), so wrist and phone agree. Its state: **red** if anything is blocked on him (a pending approval, a session problem); **amber** if something only waits; a quiet mark at zero.
- **Never colour alone:** red and amber also differ in shape (for example filled and outline), so a tinted face still tells them apart.
- **No names on the face, ever.** A count and a state only.
- **Honest about knowing.** Older than 10 minutes: a stale mark beside the count. Never heard, or nothing for an hour: "–", never "0". A zero means "checked recently, nothing needs you".

**The app** opens to one list: **what needs you, grouped by host**, red first, then amber, oldest first. A row: the focus label (or "Mother", "Perri"), the host, and why ("Waiting for approval", "Asked a question", "3 reviews waiting"). Before slice D, a pending approval row reads "Waiting for approval: answer it on your iPhone or kobe". Hosts with nothing waiting are one line ("kobe: nothing waiting"); a host the primary has not heard from says so with its last-seen time.

**Disclosure.** The watch shows a subset of what the phone shows, never more. Work hosts: counts and fixed phrases ("Details stay on <host>"). Sessions the sharing rule withholds: counted, labelled with agent and host only. With the watch locked, or the system hiding private content, labels and summaries are redacted; counts remain.

**Freshness.**

- Opening the app with the phone nearby (in a pocket, locked, the iPhone app not opened for hours) shows current state within 5 seconds.
- On home Wi-Fi with the phone out of range, opening the app still shows current state within 5 seconds.
- Every screen shows "as of 2:41 pm" when its data is over a minute old, and "Can't reach Nostromo" when a refresh fails, keeping the last list visible.
- **The complication stays correct within 2 minutes of a change, whenever the watch or phone has internet, with the iPhone app not running and off the home network. Ambitious bet.** Platform budgets make this hard (40–70 reloads a day; pushes are budgeted too). Without it the complication is only as fresh as the last time something woke it. This bet may ship after slice D; the honest stale mark and "–" ship with B.

### Slice D: approve a short request from the wrist

The watch is a full approving device for requests that fit a wrist, and a **Deny-and-hand-off** device for everything else.

**Which requests.** Exactly those the phone could answer (same focus rules, same Mac switch, same Deny-only table, all decided by the daemon), narrowed to what fits a wrist:

- **Allowable on the watch** only when the command (or, for other tools, every string in the input) is **one line of at most 120 characters** (operator decision 7, 2026-12-05), **and everything the signature covers fits on the watch**: the command, the working folder and any extra settings together at most **280 characters**. No `rm` / `rmdir` / `mv` preview. Not a file write or edit.
  *Why 120 and 280:* on a 40 mm watch, monospaced text at the default size fits about 17 characters a line and 8 lines a screen. 120 characters is about 7 lines: one screen, readable in a glance. 280 characters, with the working folder and a timeout, is about three crown turns. Beyond that the wrist stops being a glance and becomes squinting at a long string, which is exactly where a mistake hides.
- **Everything else on the watch:** the card names who and where ("Cody on kobe wants to run Bash"), says why it stays off the wrist ("Too long for your watch", or the daemon's own Deny-only reason), and offers **Deny** and **Open on iPhone**. No partial text is shown.
- **Deny is always available** wherever a card is shown. It fails safe and unblocks the session.

**Getting there.** The approval notification buzzes (slice A). He raises his wrist, taps the notification, and the watch app opens on the oldest pending card for that host. From the app's list, a "Waiting for approval" row opens the same card.

**The card.**

- Header: "Cody on kobe wants to run Bash", the focus name, the time left before the Mac times it out, and "1 of 3" when several wait on that host.
- **The exact text**, monospaced, wrapped, never truncated: the whole command, the full working folder, each extra setting ("timeout: 600000"). Drawn as on the phone: text forced left-to-right so right-to-left characters cannot reorder it; non-ASCII characters marked as on the phone; hidden characters drawn in place as `⟨U+202E RLO⟩`, the same tokens as the Mac and phone. (Hidden characters always make a card Deny-only, on every device.)
- The agent's description, if any, below the text, labelled "Cody says:". A claim, never a substitute for the text.
- At the very bottom, below the text: **Deny**, then **Allow once…** under it, each full width. Neither is the scene's double-tap action.

**Reading to the end.** "Allow once…" stays off, captioned "Scroll to the end to allow", until the **last line of the text has been fully on screen for one continuous second**, the phone's rule. He scrolls with the Digital Crown or a swipe; a double tap on the card scrolls it a page (the system default). A card that fits on one screen still waits its second. When a card becomes current, both buttons ignore taps for its first second, so a tap aimed at the previous card lands on nothing (#681's guard).

**The one deliberate gesture.** Tapping **Allow once…** never sends. It opens a confirm screen:

- It repeats the command (at most 120 characters, so it fits) and the host: "Allow `npm test -- --watch=false` on kobe?"
- At the top: **Hold to allow**, a control he must press and hold for **one second**, with a visible fill. Releasing early sends nothing. It sits in the top half of the screen, so it is never under the finger that just tapped "Allow once…" at the bottom.
- Below it: **Cancel**. Cancel is the screen's double-tap action. On this screen a double tap can only cancel.
- What can never send an Allow: a notification action (there are none), a double tap (anywhere, on any screen), a single tap, a brush, a crown turn, a Siri request, a complication tap.

**Presence.** At the moment the hold completes, the watch checks that it is **on the wrist and unlocked since the passcode was entered** (the wrist-detection condition). It never prompts. If the check fails, nothing is sent and the watch says "Put your watch on and unlock it". Deny checks the same, silently. There is no unlocked mode and no marker; each answer checks for itself.

- **Wrist Detection switched off** on the watch: the watch cannot know it is still on his wrist, so **no Allow is sent from it**. The card offers Deny and Open on iPhone, with "Turn on Wrist Detection to allow from this watch". If the app cannot tell that Wrist Detection is off, the fallback is that every Allow asks for the watch passcode, typed fresh. Either way, an Allow from a watch that was never verified on a wrist is impossible.

**Signing.** The watch signs with its own key, created in its own Secure Enclave, the same answer the phone sends: this request, a digest the watch **recomputes from what it drew**, Allow once or Deny, and the request's nonce. A changed or re-issued request cannot be approved. An answer not delivered within 60 s expires and is never delivered later.

**Results** (same words as the phone, with haptics: success for an accepted Allow, a light tap for Deny, an error buzz for anything else): "Sent", then "Allowed from Apple Watch" / "Denied from Apple Watch"; or "Answered on kobe" / "Answered from iPhone" (first answer wins); "This request changed: look again"; "Timed out on kobe"; "Expired: not sent within 1 minute"; "Approvals from devices are off on kobe"; "kobe has not accepted this Apple Watch"; revoked. Then the next waiting card, fresh, with its own read-to-end second and its own one-second guard. No "Allow all", no batch.

**Open on iPhone.** Makes that card the one the iPhone app opens on next (and hands off to the phone where the system offers it). The phone's own approval notification is already there.

**On the Mac.** "Allowed from Apple Watch · 2:47 pm" on the card and the tool row; the Approvals log and Device activity name "Apple Watch". No Mac change.

### Slice C: answer a session's single-choice question

Smaller once D exists: the same pairing, key, presence check and result states.

1. A question appears as a row in the list (and as a notification once session-question pushes exist). Tapping it shows the question (two lines, the rest under the crown) and the options as full-width buttons, label in full.
2. Tapping an option opens a confirm screen repeating the exact label: "Send “Use the other crate” to Cody on sendai?" with **Send** and **Cancel**. Cancel is the double-tap action; Send never is. A question's options were written by the session for him to pick from, so a tap (not a hold) is enough here.
3. Presence is checked at Send, as in D.
4. Results as on the phone: "Answered from Apple Watch", "Answered on sendai", "Not sent: <reason>", including "Expired" after 2 minutes unsent (D4).

Multi-select and multi-question prompts show "Answer it on <host>".

### The watch's own key, pairing and acceptance

- **Act for the watch** follows the phone's grant exactly: raise on the Mac ("Allow Apple Watch to act"); confirm on the watch with the watch passcode entered fresh, within 10 minutes; then accept on each Mac. The watch makes its key in its own Secure Enclave at confirm. The key fingerprint shows on the watch as **four groups of four, on four lines, in large monospaced type** ("3F9A / 1C2E / 77B0 / D41E"), grouped the same way on each Mac's accept screen. A second, different key confirming cancels the grant.
- **Approvals on the watch need nothing more** than Act on the watch, acceptance on that Mac, and that Mac's existing "Approvals from devices" switch. The watch is its own device: switched, accepted and revoked separately from the iPhone.
- **The phone is a pipe, never a signer.** When the watch reaches Nostromo through the phone, the phone may carry the watch's signed bytes, and cannot make or change them. The phone's own key never signs for the watch. (A locked phone could not sign anyway: its key needs Face ID.)

### Working without the phone nearby

What is realistic, given the platform:

- **Phone nearby, locked, in a pocket:** the main case. Everything works: list, cards, answers. This is how the operator described it ("mostly via the phone").
- **Watch on home Wi-Fi, phone out of range:** the watch reaches the primary on the LAN. Everything works. (The phone's VPN is not involved.)
- **Watch on cellular or a foreign Wi-Fi, phone off or away:** the watch has no tailnet of its own (no VPN on watchOS), so it cannot reach the primary. It says "Can't reach Nostromo" and keeps the last list. Notifications reach a cellular watch only as the platform allows; Nostromo promises nothing here. **Recommend: not supported.** Opening the primary to the internet for a watch is a larger security change than this PRD should make.

### Revocation, unpairing and a lost watch

- Revoked like any device: from the primary, any Mac app, or by withdrawing one Mac's acceptance. An answer arriving after revoke is refused, including one in flight. On revoke the watch clears its list and shows the revoked state.
- **A lost or taken watch:** once off his wrist it locks, and every Allow and Deny fails the presence check. Revoke from any Mac stops it for good. A watch put back on someone else's wrist needs his passcode.
- **Passcode turned off on the watch:** its key and token are deleted by the platform. It can neither act nor view until paired again. The Mac's Devices list keeps the entry, with its last-seen time, until revoked.
- **Watch unpaired, or moved to a new phone:** the watch is erased; same outcome. Revoking the iPhone does not revoke the watch, and the reverse.

---

## Slices: order and what each needs

**Recommended order: A, B, D, C.** D can come before C, and should. D reuses the approval wire, digest, Deny-only rules, result states and Mac copy that are built and installed; it needs the watch kind and the wrist limits added. It is what the operator asked for. C is then a small slice on the same footing. The complication freshness bet may ship after D.

| Slice | Daemon | Phone | Watch | Already built |
|---|---|---|---|---|
| **A** Notifications incl. approvals | A category per kind, no actions (with the approval push now being planned) | Nothing beyond the approval push; one line in notification settings about the watch's "tap to show details" | Nothing (mirroring). Real-watch check | All four push kinds, coalescing, silent replacements; the approval push is being planned |
| **B** App, complication, own pairing | Watch device kind; pairing through the phone; a read path the watch can use (it cannot speak WebSocket); counts for the complication | "Add Apple Watch"; possibly carrying the watch's reads | App, list, complication, pairing | Needs-you counts per host on the wire (slice 0); the Queue badge rule; sharing rule; pairing codes |
| **D** Approve a short request | Wrist row in the per-kind Deny-only rule (120 / 280 / no preview / no file edit, with its own reason); card delivery to an Act watch; an answer path the watch can use | Carrying the watch's signed bytes if that is the path; "Open on iPhone" landing | Act grant, Secure Enclave key, card, read-to-end, hold to allow, presence, results | The signed verb, card frame, digest and vectors, nonce, 60 s expiry, first answer wins, Deny-only table, Mac switch, "Allowed from <device>", audit, Device activity |
| **C** Single-choice question | Nothing new beyond D's paths | Nothing | Question screen, confirm | The device answer verb for questions; at-most-once; D4 expiry |

---

## Acceptance criteria

### Slice A: notifications on the wrist

1. With the phone locked and the watch on the wrist and unlocked, a Mother, Decision, Review, Summary and Approval notification each arrives on the watch only, with one haptic and the same title, subtitle and body the phone would show. Checked on a real watch.
2. On a 40 mm watch's short look, the kind and host of every title are fully visible.
3. A resolved item's silent replacement replaces the watch copy in place with no haptic.
4. Notifications from one host group together on the watch.
5. Every notification carries a category naming its kind, and no category defines an action. No Nostromo notification shows an action button on the watch.
6. A double tap on any Nostromo notification on the watch (Series 9 / Ultra 2 or later) sends nothing to any host: Device activity shows nothing.
7. No approval notification on the watch, short look or long look, enriched or not, contains the command, path, working folder or focus name. Enriched, it says at most "<agent> wants to <tool phrase>".
8. Turning off "Show full details" for a host on the phone makes the watch show only the fixed sentence for that host's next notification.

### Slice B: read-only app, complication, own pairing

9. "Add Apple Watch" on the iPhone pairs the watch as its own device: each Mac's Devices list shows "Apple Watch" separately from the iPhone, read-only, with its own last-seen time. Revoking the iPhone leaves the watch working, and the reverse.
10. The complication's number equals the phone's Queue badge at the same moment (within its staleness rules). Its state is red, amber or quiet.
11. Red and amber are distinguishable on a tinted or monochrome face.
12. No host, focus or repository name appears in the complication or Smart Stack widget, in any family, on the always-on face or otherwise.
13. With data older than 10 minutes the complication shows a stale mark. With none, or none for an hour, it shows "–", never "0".
14. With the iPhone app not opened for 4 hours and the phone nearby and locked, opening the watch app shows current state within 5 seconds.
15. On home Wi-Fi with the phone's Wi-Fi and Bluetooth turned off in Settings, opening the watch app shows current state within 5 seconds.
16. Off the home network, with the iPhone app not running, a new pending approval changes the complication within 2 minutes. **Ambitious bet.**
17. The list groups by host, red before amber, oldest first. Before slice D, a pending approval reads "Waiting for approval: answer it on your iPhone or <host>" and has no control.
18. A work host shows counts and fixed phrases only. A session the sharing rule withholds shows agent and host only. Nothing appears on the watch that the phone would not show for the same item.
19. When a refresh fails, the last list stays visible with "Can't reach Nostromo" and "as of <time>".
20. With the watch locked or the system hiding private content, labels and summaries are redacted; counts remain.
21. Slice B sends no action: Device activity after a day's use shows only reads from the watch.

### Slice D: approve a short request

22. The watch acts only after all three steps: raise on the Mac, the watch passcode entered on the watch within 10 minutes, and acceptance on that Mac. Any step missing leaves it read-only. From a non-interactive process, the raise alone changes nothing.
23. The key fingerprint shows on the watch as four groups of four characters on separate lines, identical to the Mac's accept screen.
24. With the Mac's switch on, a request whose command is one line of at most 120 characters, whose command, working folder and extra settings total at most 280 characters, with no preview and not a file write or edit, and that the phone could allow, shows Deny and "Allow once…" on the watch.
25. A request the phone could allow but that fails any rule in 24 shows, on the watch, who and where, "Too long for your watch" (or the daemon's reason), Deny and Open on iPhone, and no part of its text. A signed Allow for it from the watch is refused, and nothing runs.
26. Every Deny-only reason the phone shows (remote command, settings write, stays on host, hidden characters, secret, too long) is Deny-only on the watch with the same reason.
27. The card shows the full command, the full working folder and every extra setting, never truncated, with hidden characters as `⟨U+XXXX NAME⟩` and right-to-left text unable to reorder it.
28. "Allow once…" is off until the last line of the text has been fully on screen for one continuous second, including for a card that fits on one screen. A newly current card ignores taps on both buttons for its first second.
29. "Allow once…" never sends; it opens a confirm screen repeating the command and host. Only completing a one-second hold on "Hold to allow" sends. Releasing before one second sends nothing.
30. A double tap on any watch screen never sends an Allow or a Deny. On the confirm screen a double tap cancels.
31. Off the wrist, or not unlocked since it was put on, completing the hold sends nothing and shows "Put your watch on and unlock it". Deny behaves the same.
32. With Wrist Detection off, no Allow is sent from the watch without a freshly typed passcode; the card says how to turn Wrist Detection on.
33. A request whose text changed, or was replaced, after the watch drew it is refused "This request changed: look again", and nothing runs. The digest the watch sends is computed from what it drew; a test that alters one drawn character makes the Allow refused.
34. An answer not delivered within 60 s of signing ends "Expired: not sent within 1 minute" and is never delivered later. A replayed answer is refused.
35. Watch, phone and Mac answering together: exactly one answer takes effect; the others say who answered.
36. After a watch answer, the Mac card reads "Allowed from Apple Watch · <time>" (or Denied); the Approvals log and Device activity name "Apple Watch"; a refused attempt appears in Device activity with its reason.
37. A scripted client holding the watch's token but not the watch is refused every answer. An answer signed with the iPhone's key claiming to be the watch is refused.
38. No watch surface offers "this session", "always allow", Deny with note, Deny & stop, or answering several at once.
39. "Open on iPhone" makes the iPhone app open on that card the next time it is opened.
40. Revoking the watch anywhere refuses its next answer, including one in flight; the watch shows the revoked state. Turning off the watch's passcode leaves it unable to act or view until paired again.

### Slice C: single-choice question

41. Tapping an option opens a confirm screen with the exact label; only Send sends. The label recorded on the Mac equals the label shown.
42. Presence, expiry (2 minutes, D4), at-most-once, revoke and "Answered on <host>" behave as for the phone.
43. Multi-select and multi-question prompts show "Answer it on <host>". Questions in sessions the device cannot send to are not answerable.
44. The watch offers no message box, no Stop and no Perri actions.

## In scope

- Today's notifications checked for the wrist; a category per kind, approvals included, with no actions.
- A watch app shipped inside the iOS app: complication and Smart Stack widget, the needs-you list, item detail.
- The watch as its own device: pairing through the iPhone, Act grant, a key in its own Secure Enclave, acceptance on each Mac, revoke.
- Allow once and Deny for wrist-fit requests; Deny and Open on iPhone for the rest.
- Single-choice session questions.

## Out of scope

- Notification action buttons on any Nostromo notification, on any device (each would be a double-tap target).
- Request text in any notification or complication.
- "This session", "always allow", Deny with note, Deny & stop, batch answers.
- Messages, dictation or Scribble into sessions; Stop; Perri start or decisions; reading transcripts on the watch.
- A watch reaching Nostromo over cellular or foreign Wi-Fi without the phone.
- A watch app usable without the iPhone app.
- Siri on the watch (the Siri App Intents PRD; any intent that acts from the watch inherits slice D's and C's rules).
- Fred, Teri, mail, calendar on the watch.

## What this shares with the Apple TV, Siri and CarPlay PRDs

- **A new device kind** that the Devices list, Device activity and the Mac's "from <device>" copy must name. Better landed once for all four.
- **Pairing without a camera**, through the iPhone. The others should use the same pattern or say why not.
- **Disclosure on screens others can see:** never more than the phone shows; counts and fixed phrases always safe; names hidden when the device asks for private content.

## Product risks

- **Reflex approvals.** A buzz, a glance, a hold. The bounds: only one-line requests, read-to-end with a held second, a hold not a tap, presence each time, no batch, coalesced buzzes. Device activity has the times; watch for Allows under 3 seconds after the card opened.
- **Accidental sends.** Sleeves and double taps. No notification actions, a confirm screen whose sending control is a hold, placed away from the first tap, with double tap bound to Cancel (criteria 6, 29, 30). If the hold feels slow, the pressure will be to drop it; it should stay.
- **A watch that cannot approve most requests** would teach him to ignore its cards. If most real requests exceed 120 characters, slice D adds little beyond Deny. Check Device activity after two weeks: what share of cards were wrist-allowable.
- **A wrong zero** on the complication. Criterion 13.
- **The wrist is public.** The watch adds no text, but adds an audience. The watch's "tap to show details" setting is his lever.
- **Wider auto-allow rules by the back door** if approving from the watch is awkward. Keep it pleasant within the bounds.
- **A third app target.** A real watch is needed for every slice-B and slice-D check (no simulator stands in for networking limits, the Secure Enclave or wrist detection). The Kit's transport is a WebSocket the watch cannot use; reuse is the wire types, the digest and the signed-bytes format. Stated so slices are sized honestly.

## Decisions for the operator

Recommendation, and one line why. Decisions 1–5 block Archie; 6–8 do not.

1. **(Blocks Archie) Slice order A, B, D, C.** D reuses the approval wire already built and is what you asked for; C is small once D exists.
2. **(Blocks Archie) The watch is its own device**, paired through the iPhone, with its own key in its own Secure Enclave, Act granted in the same three steps and accepted on each Mac. The phone cannot sign for a watch while it is locked in your pocket, and a copied token stays useless.
3. **(Blocks Archie) Wrist limits: one line of at most 120 characters (as you decided), and at most 280 characters for everything signed** (command, working folder, extra settings); anything else is Deny or Open on iPhone. 120 is one screen on a 40 mm watch; the working folder is signed, so it must be shown too.
4. **(Blocks Archie) The Allow gesture:** read to the end with the crown (last line visible for one second), tap "Allow once…", then **hold "Hold to allow" for one second** on a confirm screen, with double tap bound only to Cancel. A hold cannot come from a sleeve, a tap or a double tap.
5. **(Blocks Archie) Presence = on the wrist and unlocked since the passcode, checked silently at each answer; with Wrist Detection off, no Allow from the watch** (Deny and Open on iPhone still work). It is the watch's equivalent of Face ID per Allow, and with detection off the watch cannot know who wears it.
6. **Where the watch works: phone nearby (even locked) or home Wi-Fi; not over cellular without the phone.** The watch has no VPN, and opening the primary to the internet is a bigger change than a watch justifies.
7. **The complication's 2-minute freshness bet ships after D**; the stale mark and "–" ship with B. Approvals matter more than a live count, and the platform budgets make freshness the costliest part.
8. **Rename the read-only tier from "Watch" to "View"** in all copy before slice B ships. "Apple Watch is on Watch" confuses.

## Operator decisions, 2026-12-07

"Agreed on all. Proceed." Decisions 1 to 8 above are settled as recommended. Ready for Archie.
