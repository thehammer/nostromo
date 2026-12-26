---
node_id: carplay
title: "Nostromo in CarPlay: ask about your work by voice while driving"
grain: goal
status: framing
parent_id: null
created: 2026-11-30
updated: 2026-12-03
---
# PRD: Nostromo in CarPlay: ask about your work by voice while driving

**Author:** Ada
**Status:** Draft for the operator, 2026-12-03. Feasibility is **unconfirmed** (see the verdict). Nothing here should reach Archie until the entitlement question is answered.
**Source:** the operator, 2026-12-03: "CarPlay (while running could it operate in TTS/STT mode, or no way to do that without Siri?)". He asked for it as its own feature.
**Builds on:** `docs/prds/device-chat-and-perri-review.md` (the Watch and Act tiers) and the D1-D8 decisions of 2026-11-30, `docs/push-enrichment.md` (what may be said about an item off the Mac), PR #569 (`disclosable_text` for labels and summaries), the `Sensitive` class in `src/ipc/peer.rs`.
**Siblings, written in parallel:** Siri App Intents (voice through Siri, no CarPlay entitlement), Apple Watch, Apple TV. See "What the four share".
**Surface:** the iPhone app, shown on a car's CarPlay screen and heard through the car's speakers. Nothing changes on the Mac.

> **Verdict:** a real CarPlay app for this purpose is **allowed by Apple's rules since iOS 26.4**, but
> **whether Apple will grant the entitlement to a personal app that is not on the App Store is unknown**,
> and no public source answers it. Recommendation: **apply now (it is a form), build nothing until it is
> granted, and treat the Siri App Intents PRD as the car experience in the meantime.** Even if granted,
> a CarPlay app is useless away from home until the phone can reach the primary off the LAN (decision 2).

---

## Problem

The operator drives with work in flight: Mother jobs running, Cody focuses mid-turn, a session waiting on him. Today the car tells him nothing. The phone app needs his eyes and hands, which he must not use while driving, and Nostromo's notifications do not appear on the CarPlay screen at all (CarPlay shows notifications only from CarPlay apps in a few categories). So he arrives not knowing whether a focus has been blocked for forty minutes, or finds out by picking up the phone at a light.

He asked whether the car could be a voice interface ("TTS/STT mode") in its own right, rather than going through Siri.

## Audience

The operator alone, driving, phone in a mount or a pocket and locked, the car's screen in peripheral view. Short trips and commutes, a few times a week. He wants one question answered in a few seconds ("does anything need me?") and occasionally a second ("what is Cody in Nostromo doing?"). Passengers are sometimes present, including people who should not hear about work. He cannot read, cannot unlock the phone, and cannot be asked to decide anything with consequences.

---

## What Apple allows today

Read 2026-12-03. Primary source: **Apple's CarPlay Developer Guide, revision dated 2026-10-13** (developer.apple.com/carplay, PDF). Others as cited.

**Categories.** Every CarPlay app needs an entitlement for one category, granted by Apple, and categories cannot be combined (except EV charging with fueling). The current list: audio; communication (SiriKit messaging and VoIP); driving task; EV charging; fueling; navigation; parking; public safety; quick food ordering; video (iOS 27); **voice-based conversational (iOS 26.4)**. Widgets and Live Activities appear in CarPlay without any entitlement (iOS 26). *(Guide, 2026-10-13, "CarPlay app categories", "Entitlements".)*

**The voice-based conversational category exists and is the right one.** Entitlement `com.apple.developer.carplay-voice-based-conversation`, minimum iOS 26.4. Apple's own definition: "Voice-based conversational apps enable conversations with voice assistants." Its three extra rules, verbatim:

1. "must have a primary modality of voice upon launch; and after launch, appropriately respond to questions or requests and perform actions."
2. "Only hold an audio session open when voice features are actively being used."
3. "Optimize for voice interaction in the driving environment (for example, don't show text or imagery in response to queries)."

**Templates:** action sheet, alert, grid, list, tab bar, information, point of interest, and the **voice control** template; at most **3 templates deep**, root included. The voice control screen "must [be displayed] while voice-based services are active"; since 26.4 it may carry up to 2 action buttons plus leading and trailing navigation-bar buttons. **Recording** is generally forbidden in CarPlay, with an explicit exception for navigation and voice-based conversational apps, "but only in conjunction with the voice control template." *(Guide, "Templates", "Voice control template", "Audio handling".)*

**Rules for every CarPlay app** (verbatim excerpts): "Never instruct people to pick up their iPhone to perform a task"; "All CarPlay flows must be possible without interacting with iPhone"; "Don't include features in CarPlay that aren't related to the primary task (e.g. unrelated settings…)"; "Never show the content of messages, texts, or emails on the CarPlay screen"; the app "must be designed primarily to provide the specified feature." *(Guide, "Guidelines for all CarPlay apps".)*

**Notifications** in CarPlay are supported for communication, EV charging, parking, public safety and driving task apps only. Not voice-based conversational. *(Guide, "Notifications".)*

**Locked phone.** "CarPlay is frequently used while iPhone is in a locked state." Files with complete protection and keychain items readable only when unlocked or "when passcode set" are unavailable. *(Guide, "Accessing data while iPhone is locked".)*

**No wake word, no vehicle control.** Third-party conversational apps get no "Hey Siri"-style wake word; the driver opens the app to start. They "will not be able to control vehicle or iPhone functions." *(MacRumors, 2026-02-18, reporting the iOS 26.4 beta guide.)* Shipped examples: ChatGPT (AppleInsider 2026-03-31; MacRumors 2026-04-02), Grok (MacRumors 2026-05-08).

**How to get it.** Request at developer.apple.com/contact/carplay: "Provide information about your organization", choose the category, agree to the CarPlay Entitlement Addendum. "Apple reviews each application using predefined criteria." If granted, the entitlement is added to the developer account and must be put in a manually managed provisioning profile. **"You can't [run] your app in a CarPlay environment until you have the requested entitlement"**, which includes the CarPlay Simulator on a real iPhone. *(Apple, "Preparing your iOS app for CarPlay development", 2026.)* Apple's only guidance on review criteria for this category: enable features "meaningful to use while driving", follow the guidelines, never require the iPhone *(Apple Technology Evangelist, developer forums thread 831759, June 2026)*. On choosing a category: if the experience "resembles a phone call with a representative, expert, or concierge" it is conversational; if it resembles a radio or media player it is audio *(Apple Frameworks Engineer, forums thread 860247, late November 2026)*.

**Lead time** (anecdotes only): about four weeks for one developer; others report months with no answer (forum threads 847440, 848946, 2026).

**Testing:** CarPlay Simulator (in Xcode 27's Device Hub, or the standalone app in Additional Tools for Xcode) with an iPhone on USB; or a real car or aftermarket head unit. *(Guide, "CarPlay Simulator".)*

### What I could not confirm

- **Whether a personal app, not on the App Store, can get the entitlement**, on an individual or organisation account, for development, TestFlight or ad hoc builds. Apple's text assumes App Store distribution ("People download CarPlay apps from the App Store") and asks about "your organization". No source says personal apps are refused, and none shows one granted. **Conservative reading: assume it may be refused or never answered.** The only way to find out is to apply.
- **Whether development without the entitlement is possible** (for example in Xcode's iOS Simulator). Apple says no; I found no current counter-evidence. Conservative reading: no CarPlay work can be tested before the grant.
- **Session length, behaviour on navigation prompts and calls, steering-wheel controls.** Not documented. An unanswered forum thread (849047, September 2026) reports that a conversational session cannot be shown as a call on the car's cluster or ended from the wheel.
- **Whether the reply must be spoken by the app or the system.** The guide is silent. Since recording is allowed to the app with the voice control template, the app does its own recognition and speech; this is an inference, consistent with how shipped apps behave.
- **Whether "Siri, open Nostromo" launches the app on the CarPlay screen** as a hands-free start.
- One search summary claimed the guide says "all voice interaction must be handled using SiriKit". The 2026-10-13 guide contains no such sentence for this category; I treat the claim as wrong or out of date.

## What a CarPlay app adds beyond the Siri route

The Siri App Intents PRD covers asking through Siri with no entitlement: "what needs me", "read the latest", a dictated draft. A CarPlay app would add only:

1. **A conversation, not a one-shot.** Follow-ups without re-invoking Siri: "more", "what about Mother?", "read the next one".
2. **Its own voice and its own rules for speech**: pacing, cut-offs, "more?", a voice disclosure profile it enforces itself, rather than what Siri chooses to read out.
3. **An icon and a status screen on the car**, and a Stop button that is always in reach.

It would not add notifications on the car screen, a wake word, or any way to act. That is a modest gain over Siri, at the cost of an uncertain entitlement and a permanent obligation to follow CarPlay's rules. Hence the verdict.

---

## Today (read from `origin/main` at `3acc3135`, 2026-12-03)

- The phone reaches the primary only over plain `ws://` with a per-device token. Its transport exception covers IP literals, `.local` and single-label names only (`NSAllowsLocalNetworking`). **There is no TLS and no route from outside the home network.** A VPN that reaches the primary by IP address would pass that rule; a VPN host name (`mac.tailnet.ts.net`) would not.
- **Locked-phone access:** the pairing credential is readable after first unlock, so the app can connect while locked. The content cache, the hosted-chat cache and unsent Act drafts use complete protection and are **unreadable while locked**. The Act signing key requires a passcode-set, unlocked device and Face ID, and the Act session ends on background and lock.
- **What a device may be told:** labels and summaries pass `disclosable_text` (#569). Sensitive tags (Teri, Fred, Huey, work items), protected repositories (admin-portal, referral-monitor and additions) and work-egress hosts never send text to a device. Hosted chat is read-only on Watch tier.
- **Never from any device:** tool-permission approvals (D2), Merge, Mother actions.

---

## The experience

### Two possible products; recommend the second

**A. Talk to my agent.** The car relays his dictated words into a Claude session in a focus on a Mac and speaks the session's replies. This is a remote Act-tier conversation: every word he says is a message that can make a Mac run code. It needs the Act key, which is unusable on a locked phone; it makes voice an identity (a passenger can speak); and a session's replies are long, technical and full of paths. **Not v1; possibly never in a car.**

**B. A dashboard you can ask.** The app answers a small, fixed set of questions about state it can already read on Watch tier, composed into short spoken sentences on the phone. No model, no session, nothing reaches a Mac except the same reads the app already makes. **Recommended.** It is safe by construction and matches what he asked for. Its risk is Apple judging it not "conversational" enough (Product risks).

### Starting and ending

- He taps **Nostromo** on the CarPlay home screen. The voice control screen appears and the app says one line, then listens: "Nostromo. Two things need you." (the answer to "what needs me" is the greeting, because it is the question he almost always has). If nothing needs him: "Nostromo. Nothing needs you." Then it listens for a follow-up.
- The car's audio (radio, music) keeps playing until the app starts speaking, and resumes within 2 seconds of the conversation ending.
- The conversation ends after **8 seconds of silence**, on **"stop"**, **"thanks"** or **"that's all"**, or on the screen's **Stop** button. Stop silences speech at once, mid-word.
- A navigation prompt, a call or Siri interrupts it. After a call or Siri the conversation has ended; it does not resume mid-sentence. After a navigation prompt it resumes the sentence it was on.

### What he can ask (v1)

| He says (any close phrasing) | It answers |
|---|---|
| "What needs me?" | Count, then up to three items by focus label and reason: "Cody in Nostromo is waiting on you. Perri on Kobe has a review decision. And one more. Hear it?" |
| "What is \<focus\> doing?" | State and the focus's disclosable summary: "Cody in Hudson is working. Last: running the test suite." |
| "Read the latest from \<focus\>" | The last assistant message, only where voice reading is on for that host (see disclosure); otherwise "Reading aloud is off for Sendai." |
| "What's Mother running?" | Count and up to three job titles: "Mother is running two jobs: the sidebar drag slice, and the push relay fix." |
| "More" / "next" / "repeat" | Continues, moves on, repeats. |
| Anything else | "I can tell you what needs you, what a focus is doing, the latest from a focus, or what Mother is running." |
| "Approve", "merge", "send", "stop Cody" | "That stays at the Mac." Nothing happens. |

### How it speaks

- **Speakable only.** Nothing that is code, a path, a URL, a commit or job id, a hash, a branch name or markup is ever spoken. Such spans are dropped or replaced ("a file", "a link"). Focus names are spoken as their labels.
- **Short.** Any one answer is at most about 25 words before it stops and asks "More?". Lists stop after three items. A transcript message is read at most 60 words at a time.
- **Honest about reach.** If the primary cannot be reached, one sentence within 5 seconds: "I can't reach Tokyo from here." Never an answer from earlier, never a guess.

### What the screen shows

Only the voice control screen, in a small number of states: **Listening**, **Speaking**, **Can't reach Tokyo**, **Not paired**. No answer text, no lists, no images, no focus names on the screen (Apple's rule 3, and the reason the experience is voice-first). Buttons: **Stop**, and **Repeat**. Nothing ever asks him to use the phone.

### Spoken disclosure: stricter than the screen

A phone screen is seen by its holder; a car speaker is heard by everyone in the car. The voice profile is therefore stricter than on-screen Watch tier:

- **Never spoken:** anything from a sensitive tag (Teri, Fred, Huey, work items), protected repositories, or a work-egress host; mail, calendar and todo content; the text of any pending command, approval or decision. Those items are counted generically: "One protected focus needs you."
- **Transcript text is off for every host by default**, turned on per host in the phone app's settings (not from the car). Labels and summaries, already disclosable to the phone, are spoken.
- **Quick silence:** Stop on the screen, or "stop", ends speech at once.

### Sending (recommend: nothing in v1)

Nothing is sent to any session from the car: no message, no answer, no Stop, no Perri answer, no approval (D2), no Merge. Voice is not identity: a passenger's voice must not be able to make a Mac act.

At most, in a later slice, a **dictated draft**: "Draft for Cody in Nostromo: check the flaky test first." The app reads it back, saves it **on the phone only**, and says **"Saved as a draft."** (Never "send it from your phone": CarPlay forbids telling the driver to use the iPhone.) When he next opens the app unlocked, the draft is in that focus's message box, unsent, waiting for him to send it with the normal Act rules. Drafts expire after 24 hours and are wiped on revoke, as Act drafts are. This is the same draft the Siri PRD proposes, landing in the same place.

### Speech and audio privacy

- Recognition and speech happen **on the phone, on device**. No audio is recorded, stored, or sent anywhere: not to the primary, not to Apple's servers, not to a model.
- The primary never receives what he said, not even as text: for v1 questions the phone makes the same reads it makes today. A draft's text stays on the phone until he sends it from the app.
- Language: the phone's language; English first.

---

## Acceptance criteria

Testable in CarPlay Simulator and by inspecting what the phone sends and speaks. Criteria marked **ambitious bet** are wanted as written.

### Slice 1: the dashboard by voice

1. Opening Nostromo on the CarPlay screen shows the voice control screen and speaks the "what needs me" greeting within 3 seconds when the primary is reachable. No other template is ever more than 3 deep.
2. With music playing in the car, the music continues until the app begins to speak, and resumes within 2 seconds after the conversation ends. With no conversation active, the app holds no audio session and the microphone indicator is off.
3. "What needs me" with 0, 1, 3 and 5 items gives, respectively: "Nothing needs you"; that one item; all three; three then "And two more. Hear them?". "Yes" reads the remaining two.
4. "What is \<focus\> doing" names state and disclosable summary in at most 25 words, then "More?" if the summary was longer.
5. "What's Mother running" gives the running count and at most three job titles.
6. "Read the latest from \<focus\>" on a host with voice reading off says "Reading aloud is off for \<host\>" and speaks no transcript text. With it on, it reads at most 60 words, then "More?".
7. No spoken output in any test contains a filesystem path, a URL, a fenced or inline code span, a hex string of 7 or more characters, a branch name or a job id. (Checked over a fixture set of real summaries and transcripts containing all of these.)
8. A focus on a sensitive tag, in a protected repository or on a work-egress host is never named or summarised aloud; it is counted as "a protected focus". No mail, calendar, todo, approval or pending-command text is ever spoken.
9. With the primary unreachable, the app says "I can't reach \<primary\> from here" within 5 seconds and says nothing about focuses, Mother or counts.
10. With the iPhone locked (after first unlock since boot), criteria 1-9 behave the same.
11. "Approve", "merge", "send …", "stop \<focus\>" and "answer …" produce "That stays at the Mac." The primary receives no action of any kind from the phone during any CarPlay conversation. (Checked by recording the phone's traffic.)
12. The primary receives no audio and no recognised text from a CarPlay conversation; the phone stores no audio. (Traffic and storage inspection.)
13. Stop on the screen, or saying "stop", silences speech within 0.5 seconds. Eight seconds of silence ends the conversation and releases audio.
14. A phone call or Siri during speech ends the conversation; it does not resume afterwards. A navigation prompt pauses speech, which resumes after it.
15. The CarPlay screen never shows answer text, focus names, lists or images, and no string the app can show or speak tells him to use his iPhone.
16. A device on Watch tier gets the full slice; CarPlay never asks for Face ID or the Act tier. A revoked or unpaired phone says "This iPhone isn't paired" and nothing else.
17. Spoken focus names ("Cody in Nostromo", "Hudson", "Perri on Kobe", user labels) are recognised on device from his voice, in a moving car with road noise, at least 9 times in 10. **Ambitious bet**: the whole experience fails if he has to repeat a focus name; Archie should say early if on-device recognition cannot hit this for invented words like repo names.

### Slice 2: dictated drafts (only if decision 5 says yes)

18. "Draft for \<focus\>: \<words\>" reads the words back and, on "save", says "Saved as a draft." It works with the phone locked.
19. After he unlocks the phone and opens that focus, the draft is in its message box, unsent. Nothing reached the primary before he pressed Send.
20. A draft not sent within 24 hours is gone; revoke wipes it. A draft for a focus the car cannot name, or a protected focus, is refused: "I can't save drafts for that focus."

## In scope

- Applying for the voice-based conversational entitlement, and the go/no-go on its answer.
- A voice-first CarPlay app answering four questions from Watch-tier data, with a voice disclosure profile, on-device speech, and honest unreachability.
- Dictated drafts saved on the phone (slice 2, if chosen).

## Out of scope

- **Sending anything to a session, answering, stopping, approving, merging** from the car (product A). Revisit only with a separate PRD and a way to act that does not rest on voice.
- **Reachability off the LAN** (relay, TLS, VPN set-up). Named under decisions; designed elsewhere.
- **Notifications on the CarPlay screen** (the category does not allow them).
- Wake words or always-listening; controlling the car or the phone.
- A general chat with a model; reading code, diffs or PR bodies.
- Any change on the Mac or in what the primary sends to devices.
- Languages other than the phone's.

## Suggested slicing

0. **Apply** for the entitlement, and settle reachability (decision 2). No code.
1. **Dashboard by voice** (criteria 1-17), once granted.
2. **Dictated drafts** (18-20), shared with the Siri PRD's draft.
3. Optional, no entitlement needed: a **CarPlay widget or Live Activity** ("2 need you"), decision 6.

## Reuse, effort, testing, distribution

- **Reuse:** the Watch-tier reads, `disclosable_text`, the Sensitive and protected-repository classification, the phone's pairing and connection code, the Act draft lifetime rules. The question grammar and the speakable composer can be shared with the Siri, Watch and TV PRDs.
- **New:** a CarPlay scene with the voice control template; on-device recognition and speech; the composer and voice profile; a per-host "read aloud" setting; drafts that can be saved while locked (today's draft store cannot be written while locked).
- **Effort, honestly:** slice 1 is moderate if the composer is built once for all four surfaces. The calendar cost is the entitlement: weeks to months, or never.
- **Testing:** CarPlay Simulator with the phone on USB once granted; then his own car. Nothing CarPlay-specific can be exercised before the grant; the composer and disclosure rules can be tested without CarPlay.
- **Distribution:** the app is installed from his own account. Whether the entitlement survives that route is part of what the application must ask (decision 1).

## What the four share

Siri, Watch, TV and CarPlay are all **read-only, glance-or-ear surfaces of Watch-tier data**: the same few questions (what needs me, what is a focus doing, the latest, what Mother is running), one **speakable/glanceable composer** (short, no code or paths, counts before detail), one **disclosure profile for public surfaces** stricter than the phone screen, **no actions and no approvals** (D2), **honest unreachability**, and the same **off-LAN reachability gap**. Siri and CarPlay share the dictated draft; Watch and CarPlay share the small Live Activity. Build the composer and profile once.

## Product risks

- **Apple says no, or never answers.** Most likely failure. The PRD costs nothing until granted.
- **Apple judges a fixed-question dashboard not conversational.** The category wants an app that "respond[s] to questions or requests and perform[s] actions". Mitigation: describe it at application time as a concierge for his own work sessions; drafts are its action.
- **Useless away from home.** In a car the phone is on cellular. Without decision 2 every answer is "I can't reach Tokyo".
- **Rules change.** The category is nine months old; templates and rules moved between 26.4 and 27. Expect rework at each major iOS.
- **Spoken leakage.** A label or summary that is fine on his screen is heard by a passenger. The stricter voice profile and per-host opt-in for transcripts are the guard; watch for labels that themselves carry work names.
- **Distraction by conversation.** Even voice-only, long answers pull attention. The 25-word cap and three-item lists are the guard.

## Decisions for the operator

My recommendation first, then the main alternative.

1. **Apply for the entitlement now.** *Recommend:* yes, voice-based conversational category, stating plainly that it is a personal app for his own devices, and asking whether development and TestFlight builds are covered. *Alternative:* skip CarPlay entirely and rely on the Siri PRD.
2. **Reachability in the car.** *Recommend:* build only if the phone can reach the primary off the LAN: either a VPN he already runs, addressed by IP (works with today's app), or the future TLS/relay work. *Alternatives:* accept driveway-only (works on home Wi-Fi, which makes it nearly pointless), or wait for a relay PRD.
3. **Product A or B.** *Recommend:* B, the dashboard by voice. *Alternative:* A, talk to a session from the car, which needs a new way to act on a locked phone and accepts voice as identity.
4. **Read transcripts aloud at all.** *Recommend:* allowed, off for every host by default, turned on per host on the phone. *Alternative:* never read transcript text in the car; summaries only.
5. **Dictated drafts.** *Recommend:* yes, slice 2, shared with the Siri PRD, saved on the phone only. *Alternative:* nothing at all leaves the car's conversation, not even a draft.
6. **A CarPlay widget or Live Activity without the entitlement.** *Recommend:* yes, as a small slice regardless of the entitlement: a count ("2 need you"), no names, shared with the Watch's small Live Activity. *Alternative:* nothing on the car screen unless the CarPlay app is granted.
7. **When unreachable, say how old the last answer is.** *Recommend:* no; one sentence that it cannot reach the primary, no stale content. *Alternative:* "As of 12 minutes ago, two things needed you."
8. **Greeting.** *Recommend:* opening the app answers "what needs me" immediately. *Alternative:* a neutral "Nostromo, listening."
