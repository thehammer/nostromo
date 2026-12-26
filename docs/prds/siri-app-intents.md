---
node_id: siri-app-intents
title: "Ask Nostromo by voice: Siri and Shortcuts on the iPhone app"
grain: goal
status: framing
parent_id: null
plan_docs: [".claude/plans/siri-index.md"]
created: 2026-12-03
updated: 2026-12-19
---
# PRD: Ask Nostromo by voice: Siri and Shortcuts on the iPhone app

**Author:** Ada
**Status:** Decisions settled 2026-12-19 (first draft 2026-12-03). The operator settled all ten "Decisions for the operator" as recommended, then on 2026-12-19 changed Decision 5 to its alternative (the Mac's rule: open decisions are a separate purple group, spoken third). Ready for Archie.
**Source:** the operator, 2026-12-03, asking about CarPlay: "while running could it operate in TTS/STT mode, or no way to do that without Siri?", and about Apple Watch. He asked for the Siri route to be a separate feature.
**Builds on:** `docs/prds/device-chat-and-perri-review.md` and its decisions D1-D8 (the Watch and Act tiers, Act signing, D2 no approvals, D3 the session ends on lock, D4 2-minute expiry), `docs/prds/push-relay.md` (notifications, the VPN assumption), PR #569 (`disclosable_text`), `docs/sidebar-badges.md` (red and amber).
**Siblings, written in parallel:** `docs/prds/carplay.md`, `docs/prds/apple-watch.md`, `docs/prds/apple-tv-dashboard.md`.
**Surface:** the iPhone app's Siri phrases, its Shortcuts actions and Spotlight. Through Siri, these also reach CarPlay, AirPods, and possibly the Watch and HomePod (see "Where it works").

> Three slices, shipped in order: (1) what needs me, and Mother; (2) one
> focus by name, and reading the latest message aloud; (3) dictating a
> draft. Everything is read-only until slice 3, and even slice 3 sends
> nothing. Criteria marked **ambitious bet** are wanted exactly as written:
> they are flagged, not softened.

---

## Problem

Nostromo only reaches the operator when he can look at a screen. While driving, cooking or walking with the phone in a pocket, he can't find out whether an agent is blocked on him, what Mother is doing, or what a session just said. He has to wait until he can look, or glance at the phone when he shouldn't. Push notifications tell him that something arrived. They don't let him ask anything.

A full CarPlay app needs an entitlement and is a separate PRD. Siri is the route that exists today: if the iPhone app offers a few phrases, Siri does the listening and the speaking. That works in the car through CarPlay and with AirPods, and maybe on the Watch, because Siri itself runs in those places.

Two things make voice different from the phone's screen. First, a voice answer is heard by everyone in the car or the kitchen. Second, Siri often runs while the phone is locked, so the Act tier's signing key, which needs Face ID, isn't available. Voice access therefore needs its own disclosure rules and has to be honest about what it cannot do.

## Audience

The operator, Hammer, away from a keyboard with his iPhone locked:

- **Driving**, often with CarPlay, sometimes with a passenger (family). He wants to ask "does anything need me?" at a red light and hear one sentence. He may want to hear what a session said. He won't look at the screen.
- **At home**, cooking or moving between rooms, with the phone on the counter, AirPods in, or (unverified) a HomePod nearby. He's on the home LAN, so everything is reachable. Other people are in the room.
- **Walking or on the train**, with AirPods and his VPN usually up (`push-relay.md`).

He asks rarely, a few times a day, and wants answers short: one sentence first, more only if he asks for it. Notifications already interrupt him when something new happens. Voice is for when he chooses to ask.

## Today (read from `origin/main` at `3acc3135`, 2026-12-03)

- **The app has no App Intents and no Siri or Shortcuts integration.**
- **The phone reaches the primary (Tokyo) over `ws://` with a bearer token.** That works on the home LAN, or over his VPN when it is up. The pairing token's Keychain item can be read after the first unlock, including while the phone is locked. The Act signing key and the per-chat drafts file can't: drafts use the strongest file protection (unreadable while locked), and the transcript cache does too.
- **What a paired device is told:**
  - Focus lists, with labels and session summaries passed through `disclosable_text` (redacted, one line, capped).
  - Each session's state: idle, mid-turn, awaiting permission, crashed.
  - Pending approvals, as a stall card. The command is never answerable from a device (D2).
  - Decisions.
  - The Mother queue: needs you, held, running, queued, failed, done. Work-derived jobs are dropped.
  - Read-only transcripts, only for focuses on a personal satellite that shares transcripts, is not sensitive and is not in a protected repository.
- **What a device is never told:**
  - Teri and Fred data (the `Sensitive` class).
  - Anything beyond metadata from a `work`-egress host.
  - Authored-PR state, including check results. It is `LocalOnly`, so "Any failing PR checks?" has no data source on a device today.
- **The Mac's vocabulary:** red means needs you now (blocked on an approval, or a session problem). Amber means waiting on you (Mother holds and awaiting jobs, tracker items, a PR that needs him). Open decisions are neither: they carry the Mac's separate purple mark. The phone has no single "needs you" summary yet; its signals are spread across the focus list, the stall cards and the Mother queue.

## What Apple allows (verified 2026-12-03 against developer.apple.com and WWDC sessions)

Verified:

- **App Shortcuts** work as soon as the app is installed, with no setup by the user.
  - Every phrase must contain the app name or a synonym of it.
  - An app may have at most 10 App Shortcuts and 1,000 phrases. Every parameter value counts as a phrase.
  - A parameter in a phrase needs its values known in advance, so focus names in phrases would always be out of date. Siri can instead ask a spoken follow-up for a missing parameter ("Which focus?").
  - Flexible phrase matching is **not available on Apple Watch**: there, phrases must be spoken exactly.
- **Locked phone.** By default an intent runs while the phone is locked. An intent can require the phone to be unlocked.
  - With the "requires authentication" policy, an unlocked Apple Watch is enough, even when the code runs on a locked iPhone.
  - With the stricter "requires local device authentication" policy, the iPhone itself must be unlocked.
- **Time limit.** An intent has about 30 seconds in total and runs in the background, usually in an extension.
  - The extension shares the app's local-network permission.
  - If that permission has not been granted yet, a background connection attempt fails silently.
- **Voice-only devices** (AirPods, HomePod) read the full dialog aloud. Disambiguation lists should have five items or fewer, because the whole list is read out.
  - Interactive snippets exist for when there is a screen.
  - With the newer Siri, the system may not show an intent's dialog or snippet.
- **Entry points:** App Shortcuts appear in Siri, Spotlight and the Shortcuts app, and can be put on the Action button. Controls (Control Center, Lock Screen) run intents too.
- **Entity matching:** the app is given the spoken string to match against its own names. The newer Siri also matches on meaning and asks the user to choose between similar names.

Not verified, so these are open on purpose and slice 1 must prove them on a real device:

- whether Siri in **CarPlay** runs a third-party App Shortcut, speaks its answer, and shows its snippet on the car screen;
- whether Siri on **Apple Watch** runs App Shortcuts from an iPhone-only app (one third-party source says no);
- whether **HomePod** personal requests run them, and whether that needs the iPhone nearby;
- whether a VPN that the system brings up on demand connects for an intent running in the background on a locked phone.

---

## The experience

### Asking

He says "Hey Siri, what needs me in Nostromo?" (or a phrase from the table below), or runs the same action from Shortcuts, Spotlight or the Action button. Siri answers in one or two sentences, then offers more ("Want the rest?") when there is more. On a screen, Siri also shows a small card with the same facts. Asking changes nothing anywhere:

- no focus is marked read;
- no notification is cleared;
- nothing is acknowledged.

### The phrases (v1)

Every phrase contains "Nostromo". Each has two or three variants. These are the canonical ones:

| Intent | Example phrases | Slice |
|---|---|---|
| What needs me | "What needs me in Nostromo?", "Ask Nostromo what needs me", "Anything for me in Nostromo?" | 1 |
| Mother status | "What's Mother doing in Nostromo?", "Ask Nostromo about Mother" | 1 |
| Host status | "What's Sendai doing in Nostromo?" (Siri asks "Which Mac?" if no Mac is named) | 2 |
| Focus status | "Ask Nostromo about Cody in Nostromo", "Nostromo status of a focus" (then "Which focus?") | 2 |
| Read the latest | "Read the latest from Nostromo" (then "Which focus?"), or "…from Cody in Nostromo" | 2 |
| Draft a message | "Tell a Nostromo focus something" (then "Which focus?" and "What should it say?") | 3 |
| Open a focus | "Open Cody in Nostromo" (opens the app at that chat; the normal Face ID rules apply to sending) | 3 |

### The spoken answers

**What needs me.** Red items come first, then amber, then open decisions (the Mac's purple mark) as a third group; all three use the Mac's meaning. A decision's text is never spoken: "Perri on Kobe has a question." The answer counts only what this phone is allowed to be told. It names at most three items, then offers the rest.

- "Two things need you now, three are waiting, and one decision is open. Now: Cody in Nostromo is waiting for an approval. Claudia in Nostromo has crashed. Want the waiting ones?" Answering "yes" reads the next three, by name, with their reasons; the decisions come last ("Perri on Kobe has a question.").
- "Nothing needs you. Two Mother jobs are running." (When nothing is red, amber or an open decision, he hears one line about activity, so silence never sounds like a failure.)
- If a satellite is unreachable, the answer says so: "Kobe hasn't checked in since 9:10, so this doesn't include it."

**Mother status.**

- "Mother is running two jobs. One is held for you: focus list drag. One failed today: push relay retry. Want the queued ones?"
- Job names are spoken only under the voice profile (below). Otherwise: "One is held for you, on a work Mac."

**Host status.**

- "Sendai has five focuses: one waiting for an approval, two working, two idle."
- An offline host: "Kobe is offline. Last heard from at 9:10."

**Focus status.**

- "Cody in Nostromo, on Sendai, is waiting for an approval. It's been waiting since 2:31."
- Other states: "…is working, for six minutes now." / "…finished its turn eleven minutes ago." / "…stopped. The session crashed."
- It never reads what is being approved, or the command behind it.

**Read the latest.** This is the last message the assistant wrote in that focus. It is not the session summary, which is the opening prompt and is useless aloud.

- **It starts with when:** "Cody in Nostromo, four minutes ago:".
- **The first part is at most about 45 words (about 20 seconds),** cut at the end of a sentence.
- **Some content is replaced by a short spoken marker** and never read out:
  - code blocks: "(code skipped)";
  - tables: "(a table)";
  - file paths and URLs: "a file path", "a link";
  - long identifiers: hashes, keys, anything the redactor would mark.
  - Markdown punctuation is not pronounced.
- **"Want more?"** reads the next part. After about two minutes of speech in total: "The rest is in the app."
- **A turn that only ran tools:** "Its last turn ran tools and didn't write a message."
- **While a turn is running:** "It's working. Its last message, four minutes ago: …"

**On a screen,** the card shows the same facts. For read the latest, it shows the same trimmed text, not the full message. It has one button: Open in Nostromo.

### Never a confident stale answer

**Every answer is fetched live from the primary when he asks.** If the fetch fails, there are two cases.

**The primary is unreachable.** Siri says so within 5 seconds and gives no counts: "Nostromo can't reach your Macs from here. Connect to your home Wi-Fi or your VPN. Notifications will still reach you." (Whether a last-known answer, with its age, should be spoken instead is Decision 6.)

**The answer is partly stale.** Some state comes from a satellite that is not current, such as an asleep Kobe or a host that dropped. Siri then names that host and the time it was last heard from, as in the examples above. A count is never presented as complete when it isn't.

**Other failures:**

- **Local network permission not granted:** "Open Nostromo once to allow it to reach your Macs."
- **Not paired, or the pairing revoked:** "This iPhone isn't paired with Nostromo." Nothing else is said.
- **Voice answers turned off:** "Voice answers are off in Nostromo settings." Nothing else is said.

### Where it works

Each intent works wherever the phone can reach the primary. Today that means two places:

- **At home on Wi-Fi:** every intent, from every entry point.
- **Anywhere his VPN is up** (the train, usually): the same.

**In the car, away from home:** only if the VPN is up over cellular. If he doesn't keep it up, or if an on-demand VPN won't connect for a background intent on a locked phone (unverified), then in the car he mostly hears "can't reach your Macs". That is the honest state of things until there is a route home (Decision 7). This PRD doesn't design a relay.

**Through Siri on other devices:**

- **CarPlay and AirPods:** through Siri on the iPhone. Must be proven in slice 1.
- **Apple Watch:** unverified. If the Watch's Siri won't run an iPhone app's shortcuts, the Watch route belongs to `apple-watch.md`, through intents the Watch app itself offers. Watch phrases must be exact either way.
- **HomePod:** unverified. It would need personal requests and voice recognition. If it works, the voice profile governs it like any other listener.

### Spoken disclosure: the voice profile

A spoken answer goes to whoever is in earshot, so voice gets a profile that is stricter than the screen. **It is enforced twice:**

- **On the primary.** The primary knows a request is for speech and returns only what the voice profile allows. A scripted client asking as voice gets no more.
- **In the intent itself.** The answer is filtered again before Siri speaks it.

**What may be spoken:**

| | Spoken? |
|---|---|
| Counts, states, times, host names | Yes |
| Focus names (label if disclosable, else "Agent in Repo") on a personal host | Yes |
| Mother job names on a personal host | Yes |
| Anything from a `work`-egress host | Count and host only: "one on a work Mac" |
| A sensitive focus, or anything derived from Teri or Fred | Never named. Counted as "a private focus" only if it is red, amber or has an open decision. Never a match target. |
| A focus in a protected repository | Named. Its messages are never read. |
| What a pending approval would run, or the text of a decision | Never |
| A session's message text | Only for a host he has opted in ("Read conversations aloud", per host, off by default). Only where the Watch tier could already read the transcript on screen. |

**The settings, in the app's settings:**

- **One master switch, "Answer by voice and in Shortcuts".** It is on by default once he opens the app after updating (Decision 3). Off means every intent says only that it is off.
- **Per host, "Read conversations aloud".** It is off by default.

**Locked phone:**

- Status intents (what needs me, Mother, host, focus) run while locked. They speak only the profile above, so there is nothing more to protect.
- Read the latest also runs while locked, but only for opted-in hosts. Opting a host in is how he says that he accepts its messages being read aloud from a locked phone. Without that, the intent says "Conversations from Sendai aren't read aloud. You can turn that on in Nostromo settings."
- Open a focus always unlocks.

### Saying a focus's name

**The spoken name** is the focus's label if it has a disclosable one, otherwise "Agent in Repo" ("Cody in Nostromo"). Siri speaks the same name back to him.

**When he says a focus, it matches on any of these:**

- the label;
- "Agent in Repo";
- the repo alone ("Nostromo"), if exactly one focus is in it;
- "Agent on Host" ("Perri on Kobe");
- "the one that needs me" or "the blocked one", if exactly one focus is red.

Partial labels match too: "MCPs" for "MCPs and Jira access". Numbers are not used: they wouldn't stay attached to a focus.

**Disambiguation:**

- **Two to five matches:** Siri lists them by spoken name and host, and he picks one.
- **More than five:** "You have seven Cody focuses. Say the repo or the Mac."
- **No match:** "I couldn't find a focus called that."

A focus whose name may not be spoken is never offered as a match and is never listed in disambiguation.

### Acting by voice

**Sending by voice is not available, by design.** An Act action needs the Secure Enclave key with Face ID, and an Act session that ends when the phone locks (D3). Neither exists in a car with the phone in a cradle. Beyond that, **voice is not identity**: anyone in the car can say "Hey Siri". So no spoken phrase may make one of his Macs do anything.

- **No sending, no Stop, no answering questions, no approvals (D2), no Perri verdicts by voice.** Stop is a signed action like Escape; a passenger saying "stop it" must not interrupt his agent.
- **Slice 3 adds drafts by voice.** "Tell Cody in Nostromo the tests are in the other crate." Siri reads the text back and asks "Save it as a draft?" Saying yes puts it in that chat's message box, and Siri says: "Saved as a draft for Cody in Nostromo. Send it from the app." Nothing leaves the phone.
  - **When he next opens that chat**, the message box holds the text with a small line saying it was dictated with Siri at 5:42. Sending it is the normal Act send: Face ID, the 2-minute expiry, every refusal.
  - **If a draft is already there,** the dictated text is added below it on a new line. It never replaces it.
  - **Drafts follow the existing rules:** kept 24 hours, wiped on revoke or unpair.
  - **A draft spoken while the phone is locked must be there when he unlocks.** **Ambitious bet:** the drafts file is unreadable while locked today, and the car is exactly where he will dictate.
  - **Refusals, spoken in the existing device phrasing:**
    - a work host: "Details stay on Kobe";
    - a sensitive or protected focus: "That focus can't be messaged from your iPhone";
    - a phone without Act, or a host that hasn't accepted it: "This iPhone can't send to Kobe yet";
    - text beginning with "/": "Slash commands stay on Sendai";
    - an "@" mention, under the same rule as sending.
- **Open a focus** opens the app at that chat. That is all it does. Sending still needs Face ID, so it is no use while driving, and Siri doesn't pretend it is.

### Notifications

Intents are for asking. They never post a notification, never repeat a push, and never change what push will send later. Push stays the way he hears about new things. Neither one assumes the other has run.

---

## Acceptance criteria: slice 1, what needs me and Mother (read-only)

1. On a phone where the app has been opened once and is paired, "What needs me in Nostromo?" works with no setup in Shortcuts or Siri. The same action appears in the Shortcuts app and in Spotlight, and can be assigned to the Action button.
2. With one approval pending on Sendai and one held Mother job, the spoken answer gives one "now" item and one "waiting" item in that order. Each is named by its spoken name with its reason. The counts equal the ones the app's own lists show at that moment.
3. With four red items, the answer names three and asks "Want the rest?". Saying yes names the fourth. Saying no ends the answer.
4. With nothing red, amber or an open decision, the answer says "Nothing needs you" plus one line about activity.
5. "What's Mother doing in Nostromo?" speaks the running, held-for-you and failed-today counts, and names the held jobs first.
6. With the primary unreachable, both intents say "can't reach your Macs" within 5 seconds of the request and speak no count.
7. With Kobe asleep and the primary reachable, the answer names Kobe and when it was last heard from, and says that the answer doesn't include it.
8. With the local network permission never granted, the intents say to open the app once. A revoked or unpaired phone says only that it isn't paired.
9. With "Answer by voice and in Shortcuts" off, every intent speaks only "Voice answers are off in Nostromo settings", and no request reaches the primary.
10. A sensitive focus that is red is counted as "a private focus" and never named. A work-egress host's held job is spoken as "on a work Mac". Neither answer contains the approval's command, a decision's text, a Teri or Fred string, or a label from a work host. Checked with fixtures that seed such strings, over the spoken text, the on-screen card, and the Shortcuts output.
11. A scripted client asking the primary for the voice summary receives nothing outside the voice profile, even when it claims to be a device with full Watch-tier rights.
12. Both intents run on a locked iPhone and answer without asking to unlock.
13. Asking marks no focus read and clears no notification. A push due for the same item still arrives.
14. On home Wi-Fi, the spoken answer begins within 3 seconds of the end of the phrase. **Ambitious bet:** this is a cold connection from the background, and an answer that takes as long as unlocking the phone and looking isn't worth asking for.
15. Verified by hand on real hardware, and recorded in the PR, for each of CarPlay, AirPods, Apple Watch and HomePod: does the phrase run, is the answer spoken, and is the card shown. Where it doesn't work, the PR says so. This criterion is met by an honest record, not by every place working.

## Acceptance criteria: slice 2, one focus, and reading aloud

16. "Ask Nostromo about a focus" asks "Which focus?". Each of these resolves the focus Cody in Nostromo on Sendai, and the answer speaks its state and how long it has been in it:
    - its label;
    - "Cody in Nostromo";
    - "Nostromo", when it is the only focus in that repo;
    - "Cody on Sendai".
17. With three Cody focuses, saying "Cody" gives a three-item choice by spoken name and host. With seven, Siri asks for the repo or the Mac and lists none.
18. "The one that needs me" resolves when exactly one focus is red. With two red focuses, Siri offers both.
19. A sensitive focus never appears as a match or in a list, even when its exact name is spoken.
20. "What's Sendai doing in Nostromo?" speaks the counts by state. An offline host gives "offline, last heard from …".
21. "Read the latest from Cody in Nostromo", on a host opted in to reading aloud:
    - starts with the message's age;
    - speaks at most about 45 words, ending at a sentence end;
    - replaces code blocks, tables, paths, URLs and redacted tokens with their spoken markers, which a fixture message containing each checks;
    - asks "Want more?". Each yes reads the next part, until about two minutes of speech in total, then "The rest is in the app."
22. On a host not opted in, it refuses with the settings sentence and reads nothing. For a focus whose transcript a Watch-tier device can't read (work host, sharing off, sensitive, protected repository), it refuses whatever the opt-in.
23. A turn with no assistant text says it ran tools and wrote no message. A running turn says it's working, then gives the last message with its age.
24. Read the latest works on a locked phone for an opted-in host and asks to unlock for none of these intents. **Ambitious bet:** the transcript cache is unreadable while locked today, so the text must come live from the primary.

## Acceptance criteria: slice 3, a draft by voice

25. "Tell a Nostromo focus something", with a focus and text, reads the text back and asks to save it. Saying yes saves it, and Siri says "Saved as a draft for <name>. Send it from the app." No frame that sends, stops or answers reaches the primary; this is checked on the wire.
26. Opening that chat shows the text in the message box with a line saying it was dictated with Siri, and the time. Sending it asks for Face ID exactly as typed text does.
27. With a draft already present, the dictated text is added below it. The earlier text is unchanged.
28. A draft dictated on a locked phone is in the message box after unlock. **Ambitious bet** (see "Acting by voice").
29. Drafting is refused, each with its sentence and nothing saved, for:
    - a work host;
    - a sensitive or protected focus;
    - a Watch-tier phone, or a host that hasn't accepted it;
    - text starting with "/".
30. No phrase sends a message, stops a turn, answers a question, an approval or a Perri decision, or starts a review. Asking for any of these is answered "You can't do that by voice. Open Nostromo to do it." and nothing changes.
31. "Open Cody in Nostromo" opens the app at that chat. On a locked phone, iOS asks to unlock first.

---

## In scope

- Seven intents across three slices. App Shortcut phrases, Shortcuts actions (each one also returns its facts as values for automations, such as "when I get home, ask Nostromo what needs me"), Spotlight, the Action button.
- The voice profile, enforced on the primary and again on the phone. The master switch and the per-host reading-aloud opt-in.
- Spoken and on-screen answers, follow-ups, and focus matching with disambiguation.
- Honest unreachable and partly-stale answers.
- Drafts by voice, which never send.

## Out of scope

- **A CarPlay app** (`carplay.md`), **a Watch app or complication** (`apple-watch.md`), **a TV dashboard** (`apple-tv-dashboard.md`).
- **Control Center controls, Lock Screen widgets, Live Activities.** Leave glanceable surfaces to the Watch and TV PRDs (Decision 9).
- **Sending, Stop, answering questions, approvals, Perri verdicts, merging, or any Mother action by voice.**
- **"Any failing PR checks?".** A device isn't told authored-PR state today, and changing that is a disclosure decision of its own (Decision 8).
- **A relay, wss://, or any new route home.** Named under Decision 7, not designed here.
- **iPad-specific behaviour** (the same app; nothing extra). **Mac Siri.**
- **Siri reading a notification's content.** That is the push relay's business.

## Product risks

- **Overheard in the car or the kitchen.** Hence the profile, no message text unless opted in per host, and no approval or decision text ever. Watch whether he opts hosts in and then regrets it.
- **Voice is not identity.** A passenger or a child can ask. The profile makes what they can hear harmless, and the absence of any acting verb makes what they can do nothing.
- **"Can't reach your Macs" every time in the car.** If the VPN isn't up on the road, the feature becomes a home-only toy, and he will stop trying. Criterion 15 and Decision 7 are there so this is found out in slice 1, not after slice 3.
- **"Nostromo" in phrases.** Siri may mishear an unusual app name. An app-name synonym may be needed. Watch has no flexible matching at all.
- **Answers that drift from the screen.** If Siri says two and the app shows three, he will trust neither. Criterion 2 ties the spoken counts to what the app shows.
- **A stale answer said confidently is worse than none.** Hence live fetch, a named stale host, and no counts when unreachable.
- **Apple may change Siri** (the newer Siri may skip an intent's dialog or snippet). Answers must still be correct when only the spoken result survives.

## What the four device PRDs share

The Siri, CarPlay, Watch and TV PRDs all need the same four things:

- **One "glance summary"** (red, then amber, then open decisions as the Mac's purple group, counts and the top few by name) that every surface reads, so the car, the wrist and the TV agree with the Mac.
- **A disclosure profile stricter than the phone's screen**, for spaces where others hear or see, enforced at the primary.
- **An honest unreachable and stale state**, because every one of them lives off the home LAN some of the time, on today's LAN-or-VPN reachability.
- **Read-only by default**, because Act signing needs Face ID on an unlocked phone.

They should be specified once and referenced, not reinvented four times.

## Decisions for the operator

My recommendation first, then the main alternative.

**Settled 2026-12-19: all ten as recommended; Decision 5 then changed to its alternative the same day.** In short: (1) read-only through slice 2, slice 3 adds drafts sent by hand, no Stop by voice; (2) read the latest on a locked phone for opted-in hosts only, the opt-in is the consent; (3) the master switch defaults on, strict profile, every host's reading aloud off; (4) Mother job names spoken for personal hosts; (5) **changed 2026-12-19 to the alternative:** "needs me" is the Mac's red and amber limited to what a device is told, with open decisions as the Mac's separate purple mark, spoken as a third group (not red); (6) unreachable says so and gives no counts; (7) rely on the VPN he already runs, slice 1 proves whether it comes up for a background intent on a locked phone; (8) no PR checks by voice in v1; (9) no controls or widgets here; (10) a dictated draft is added below an existing one. The alternatives below are kept for the record only.

1. **Acting by voice.** *Recommend:* read-only through slice 2. Slice 3 adds drafts that he sends by hand. No Stop by voice. *Alternative:* add Stop by voice behind a spoken confirmation. But voice is not identity, and Stop is a signed action, so it would need its own exception to the Act rules.
2. **Read the latest on a locked phone.** *Recommend:* allowed for hosts he has opted in to "Read conversations aloud"; the opt-in is the consent. *Alternative:* always require an unlock (an unlocked Watch would count). That is safer, but it makes reading aloud unusable in the car.
3. **The master switch's default.** *Recommend:* on, with the strict profile and every host's reading aloud off. *Alternative:* off until he turns it on.
4. **Mother job names aloud.** *Recommend:* spoken for personal hosts, like focus names. *Alternative:* counts only for Mother.
5. **What "needs me" counts.** *Recommend:* the Mac's red and amber, limited to what a device is told, and open decisions counted as red, because they time out. *Alternative:* the Mac's exact rule, where decisions are a separate purple mark, spoken as a third group.
6. **Unreachable.** *Recommend:* say so and give no counts. *Alternative:* give the last-known answer with its age ("as of 25 minutes ago, two things needed you").
7. **Reaching home from the car.**
   - *Recommend:* rely on the VPN he already runs, and make slice 1 prove whether it comes up for a background intent on a locked phone.
   - *Alternatives:* accept home-only for now; or put a relay or wss:// route on the roadmap (the D8 addendum already plans wss://), shared with the CarPlay and Watch PRDs.
8. **PR checks by voice.** *Recommend:* not in v1. *Alternative:* let a device be told the counts of his PRs with failing checks (no titles), which is a change to the `LocalOnly` rule.
9. **Controls and widgets.** *Recommend:* none here. Shortcuts and the Action button give one-press access, and glanceable surfaces belong to the Watch and TV PRDs. *Alternative:* a Control Center control that runs "what needs me", cheap once the intent exists.
10. **A dictated draft when one already exists.** *Recommend:* add it below the existing text. *Alternative:* refuse and say so, which loses what he dictated while driving.
