# Show composed pane content as A2UI: trust, state, and the first slice

**Status:** agreed by the operator, 2026-11-30 (the four open questions
at the end are answered). Hudson roadmap step 5
("content and ask"), content half only. Direction and spike:
`docs/plans/hudson-content-a2ui.md` (verdict: adopt, official SwiftUI
renderer, pinned `v0.12.0+swift`, `0c08d86`, protocol v1.0). This document
says what the user and the agents must see and be able to rely on. How it is
built is Archie's plan, which pairs with this file under the same slug.

Not reopened here: composed content travels as A2UI; documents, code, diffs,
PR conversations and terminals keep a native text view; approvals and
decisions never go through A2UI; the renderer and its pin; Hudson stays
generic.

## Problem

Today an agent that has something structured to show has two choices. It can
use one of the kinds Nostromo already knows (a PR queue, a ticket, a file),
or it can push a `json_snapshot`, which both apps draw as a flat list of keys
and values in a monospaced font. There is nothing between those. An agent
cannot show a status card, a short checklist, a small form or a gauge without
someone adding a new content kind to the daemon, the Mac app and the iPhone
app and shipping all three.

Agent-written content is also fragile. Only content the daemon fetches for a
bound pane is replayed: an iPhone that connects after an agent pushed a
`json_snapshot`, or the Mac app after a relaunch, shows "waiting for
content…" in that pane until the agent pushes again. A daemon restart loses
it outright.

Adopting A2UI fixes the first problem and makes the second one urgent: once
agents can compose real interface (buttons, text fields, images, links),
that interface is third-party content inside a trusted app. It needs rules
before it ships, and the spike's verdict was taken without them.

## Audience

- **The operator at the Mac**, working in several focuses at once, glancing
  at panes an agent arranged while typing in a terminal next to them. Frosted
  panes over a dimmed backdrop, Dark by default, Light sometimes. Reads a
  composed pane in a second or two and expects it to look like the rest of
  the app.
- **The operator on iPhone or iPad**, away from the desk, attaching to a
  focus that has been running for hours. Expects the panes to show what the
  Mac shows, immediately, without asking the agent to repaint.
- **Agents** (Claude sessions in a focus) that compose a pane and need to
  know it was drawn, what the person did with it, and what they are not
  allowed to put in it. They read tool errors literally, so refusals must be
  named.
- **Hudson's future second host** (Maisie), only as a reader of the generic
  half: whatever this work puts in Hudson must make sense with no Nostromo
  words in it.

## Words used in this document

"Surface" already means one screen's layout in Hudson, and one interface tree
in A2UI. Using it for both would make every sentence ambiguous, so:

| Word | Meaning | Rejected |
| --- | --- | --- |
| **Surface** | Hudson's: one screen's layout that an agent arranges. Unchanged | Renaming Hudson's word: it is built, documented and in fixtures |
| **Pane** | Hudson's: a leaf of the layout | |
| **Described interface** | One A2UI tree: its components and its data model. A pane holds at most one. In A2UI's own messages and code it is still a "surface"; our prose never calls it that | "Card" (a described interface is often a list or a form), "widget" (implies code), "view" (Nostromo already uses `view_id`) |
| **Author** | Who sends a described interface: the **daemon** (first-party: Nostromo's own code composes it from data it fetched) or an **agent** (third-party) | |
| **Intent** | A named action a described interface sends back when the person taps or submits. A2UI calls it an action; we say intent to stress it is a name, not a call | "Action", which Nostromo already uses for `PaneAction` and document buttons |
| **Frame** | The host-drawn border and label around an agent-authored described interface | |
| **Catalog** | A2UI's: the set of components and functions a described interface may name | |

These words go into Hudson's docs as well, with the same meanings.

## The principle

**Agent-authored interface is third-party content. It can inform; it cannot
instruct.** It is the same rule the event plane applies to facts versus
content. A described interface can show the person anything the agent could
have written in its transcript, and can offer choices whose answer goes back
to that agent. It can never fetch anything, open anything without a tap,
pass itself off as Nostromo, or obtain a permission.

Daemon-authored described interfaces are Nostromo's own views written in a
new format. They follow the same rendering rules (no fetching, the same
catalog) but are not framed and may carry host intents. Authorship is decided
by the path the content arrived on, never by anything in the message: an
agent cannot claim to be the daemon.

## Trust rules

These apply to every described interface on every device. Each says why, and
what was rejected.

**T1. Nothing is fetched because of a described interface.** No image, font,
video, audio, stylesheet or link preview is loaded from the network by
rendering, tapping or scrolling. An image may only come from data the host
already holds (inline image data under a size cap, or an asset the app
ships). Why: an image URL can carry data out ("pixel with the PR title in the
query string") and loads content nobody vetted. Rejected: an operator-managed
allowlist of origins in the first slices. It adds a settings surface and a
way to get the rule wrong, for no use case we have yet. It can be added later
without breaking anything; removing it later would.

**T2. Agent text is text.** Strings an agent supplies (in components or in
the data model) are shown as written. Markdown in agent text may render
emphasis, code and lists, but a markdown image is shown as its alt text and
never loaded (T1), and a markdown link follows T5. Why: the basic catalog's
`Text` renders markdown, which would otherwise turn any string into a link or
an image request.

**T3. A closed allowlist of components and functions.** Allowed for agents:
the basic catalog's `Text`, `Icon`, `Row`, `Column`, `List`, `Card`, `Tabs`,
`Divider`, `Button`, `CheckBox`, `TextField`, `DateTimeInput`,
`ChoicePicker`, `Slider`, the formatting and validation functions, and the
custom components listed under "Custom components". Not allowed: `Video` and
`AudioPlayer` (remote media, autoplay, no use case), `Modal` (it can cover
the pane and look like a system sheet), `Image` with a URL (T1). Any function
with an effect outside the described interface is not allowed; the only way
out is an intent. A described interface naming anything outside the
allowlist is refused whole when the agent sends it (see T8), not drawn with
holes. Why refuse whole: a form missing its submit button is worse than a
clear error. Rejected: dropping unknown parts silently, which is A2UI's
default for an unresolvable component. We keep that default only for a
newer component reaching an older app (version skew), where refusing would
blank a pane the person was using.

**T4. An intent is a name returned to the host, never a call.** A tap sends
the intent's name, the pane, the component, and the values the described
interface declared for it. The host then does one of three things:
- an **agent-authored** described interface: the intent is delivered to the
  agent that authored it, as information, in the same way other notices
  reach a session. Nothing else happens;
- a **daemon-authored** one: the daemon carries out the intent if it is one
  of its own closed set (for example "open this PR");
- an **unknown** intent (not declared by the described interface, or not in
  the daemon's set): nothing happens, the control shows that it was not
  accepted, and the author is told. It is never guessed at or forwarded
  elsewhere.

An intent is not consent. An agent must not treat a tap as permission for
anything it would otherwise ask about; that is what the decision registry is
for. The tool documentation says so in those words.

**T5. Links open only on a tap, and say where they go.** A link in a
described interface opens only `https:` addresses (the rule `document` panes
follow today), only when tapped, and the destination's host is visible before
the tap (shown beside the link, or on hover on Mac and long-press on iPhone).
Any other scheme does nothing. Why: a link whose label says "github.com" can
point anywhere.

**T6. Agent-authored content is always framed, and never looks like
Nostromo asking.** Every agent-authored described interface is drawn inside a
frame the host draws: a consistent border and a label naming the agent that
composed it (its focus tag). The frame cannot be hidden, covered, restyled or
scrolled away by the described interface, and the described interface cannot
draw outside its pane. Alongside it, one rule the operator can learn once:
**Nostromo never asks for an approval or a decision inside a pane.**
Approvals and decisions appear only in their own host interface. Anything
inside a pane that looks like an approval is not one. Why both: we cannot
stop an agent writing "Allow rm -rf?" next to a button, so we make it
recognisable instead (the frame) and harmless (a tap is only an intent, T4).
Rejected: banning words like "Approve" or "Allow" in labels, which is easy to
evade and blocks honest uses.

**T7. Audience follows the pane.** A2UI has no sensitivity field, so a
described interface carries the classification of the pane and focus it is
in, exactly as other pane content does today: a sensitive focus's panes never
leave the Mac, and a network peer (iPhone, iPad, another host) receives a
described interface only where it would receive that focus's other pane
content. An agent may mark its described interface sensitive, which tightens
this; nothing an agent sends can loosen it. Every described interface counts
as personal under Hudson's audience rule, so none reaches a shared-room
display (Nostromo has none today; the rule exists before the display does).
Why: one rule, enforced in one place, already understood.

**T8. Refusals are named, at the agent, before anything is drawn.** A
described interface that breaks T1 to T7 or the size limits is refused when
the agent sends it, with a reason that names the rule (for example
`disallowed_component: Modal`, `remote_image`, `too_large`). The pane keeps
what it showed before. Devices also refuse to fetch or run anything the rules
forbid, even if something reached them, but the agent learns about a refusal
from its tool call, not from a blank pane.

**T9. What the person types.** An agent may ask the person to type short,
non-secret text: a name, a comment, a number, a date, a choice. It must not
ask for passwords, tokens, keys or other secrets, and there is no
secure-entry field in the allowlist. The tool documentation says so, and the
frame (T6) tells the person who is asking. Where typed text goes:
- while being typed, it stays on the device where it is typed. It is not sent
  keystroke by keystroke, not replayed to other devices, and not kept by the
  daemon;
- when the person submits (an intent that declares the field's value), the
  value goes to the authoring agent only, and becomes part of that agent's
  session like anything else the person tells it.
Why: typed text is the person speaking to one agent. It should travel exactly
as far as a message typed into that agent's terminal, and no further.
Rejected: syncing in-progress input across devices. It is a convenience
nobody has asked for, and it would store half-typed text on the daemon.

## Generic (Hudson) versus Nostromo

| Goes into Hudson (public, generic) | Stays in Nostromo |
| --- | --- |
| The binding: a pane holds at most one described interface; the vocabulary above | Which content kinds move, and in what order |
| The trust rules T1 to T9, worded without Nostromo's names ("the host", "an agent", "a network peer") | Which focuses are sensitive; network-peer and satellite rules; `LocalOnly` |
| The frame as a renderer requirement for third-party content | The frame's label (a focus tag) and its look |
| Replay semantics: the host holds the current state of each described interface and gives a newly attached renderer that state, collapsed | Where the daemon keeps it, persistence across restart, the limits' numbers |
| The observe extension: a renderer reports, per pane, which version of a described interface it drew and its error count | `get_render_state` / `get_view_state` wording for agents |
| A generic instruments catalog (status dot, gauge, and similar) that Maisie will also need | The PR row component and any other component that names a Nostromo thing |
| Style hooks so the basic catalog can look native under a host's containers | Nostromo's actual styles, opacity settings, colours |
| | Intents the daemon handles (`open_pr` and so on), the agent tools, the decision registry |

Test for which side a thing belongs on: if the sentence describing it needs
the words PR, focus, agent name, daemon, Perri, Huey or Mother, it is
Nostromo's.

## State and replay

- **The daemon holds the current state of every described interface**, for
  both authors: its components and its data model, per pane. It is the
  natural home because it already holds each pane and its binding, and it is
  the only party present for every device.
- **What a device gets on attach** is the current state, collapsed into one
  creation and one data model, never the history of updates. Structure first,
  then content, as today.
- **Daemon-authored** described interfaces are regenerated from their bound
  source on restart, as bound panes are today.
- **Agent-authored** described interfaces survive a daemon restart and an app
  relaunch: they are restored with the pane. This is new; today agent-written
  content is lost on restart and missing on late attach. They are discarded
  when their pane is removed or the focus's panes are reset.
- **Limits.** One described interface may hold at most 500 components and a
  data model of at most 1 MB (the spike's 3,000-line document was 93 KB).
  Over the limit the update is refused as `too_large`, named, and the pane
  keeps its last good state. Authors may update as often as they like;
  devices may skip intermediate states and always converge on the latest
  within a second of it being sent. These numbers are mine, not measured;
  Archie may move them with evidence, but the behaviour (a stated limit, a
  named refusal, last good kept) is the requirement.
- **When the authoring agent's session ends** while its described interface
  is shown, the content stays (it still informs), its controls become
  disabled, and the frame says the agent has ended. A tap explains that and
  does nothing else. If the same focus resumes its session, the controls
  come back.

## Which pane kinds move, and in what order

| Kind | Decision | Why |
| --- | --- | --- |
| `json_snapshot` | **Becomes A2UI. Slice 1** | The clearest win, the least to lose, drawn on both platforms today, and its native view has no anchors, emphasis or actions to rebuild. It exercises the daemon emitting A2UI, both renderers, replay and observe with nothing else in the way |
| (new) agent-authored described interface | **Slice 2** | The product reason for adopting A2UI: an agent shows something new without a client release. It is the first slice that needs T1 to T9 in force, intents to agents, and the frame |
| `pr_list` | **Becomes A2UI. Slice 3** | The spike's best result. But today's queue has bucket sections, a "reviewing" row, marks from `nostromo.show` anchors, ticket chips, side-pane commands and Approve (Mac context menu; iPhone swipe with a confirmation). Parity is real work, and Approve is a consequential action: it must stay a host affordance whose target comes from the daemon's queue, never from data in the described interface |
| `text` | Stays native | Selection across the whole text works today; the basic `Text` renders markdown and would change what plain text looks like. Nothing to gain |
| `loading`, `error` | Stay native; not content | They are pane state, which is Hudson's (see "What Hudson would add around a surface"). Moving them into Hudson's pane is separate work |
| `document`, `ticket` | Stay native for now; revisit after slice 3 | Banners and buttons would map well, but the body is long markdown that must stay selectable. Candidates for A2UI with a wrapping component for the body, once slices 1 to 3 have been lived with |
| `pr_conversation`, `code`, `diff` | Stay native | Decided. Text selection across lines |
| `terminal` | Native, always | Decided |

**Is a custom component that wraps the native text view worth having?** Not
to replace a document pane: the native pane already works, and wrapping it
adds a layer without changing what the person sees. It is worth having for
one thing: **a short excerpt inside composed content**, such as a card that
shows ten lines of a file or a quoted comment next to buttons. That is where
an agent has nowhere good to put code today. So: build it when slice 2 or a
later kind needs an excerpt, with selection that works across lines, and not
before.

**Parity, for each moved kind,** means: the same information, the same
order, the same interactions on each platform that has them today, no new
blank or "waiting" states, the same behaviour on attach or better, and an
appearance the operator judges at the screen to be at least as good as the
native view in Dark and Light. Generalising (new layouts, new interactions)
comes in a following change, named as such.

**Slice 1 ships on Mac and iPhone/iPad together.** `json_snapshot` is drawn
on both today; leaving one on the old view would mean two looks for one kind
and no point at which parity can be declared. The replay criterion also needs
a second device to be meaningful. The Mac is judged first.

## Appearance

The spike's stock look was "a little off": the basic catalog draws its own
grey card with a shadow, its own bordered text field and its own button. The
requirement is that composed content looks like Nostromo, not like A2UI's
sample app.

- Cards, buttons, text fields, lists and dividers use Nostromo's type,
  colours, spacing and corner radii, and match the native panes beside them.
  No drop shadow, no grey card fill of A2UI's own.
- A text field looks like the platform's own text field (Mac and iOS), not a
  bordered grey box. The basic catalog has no style hook for it; how it is
  replaced is Archie's.
- Under frosted panes, composed content lets the pane's wash show through:
  no opaque fill behind a described interface or its cards. Cards are told
  apart by a hairline or a light tint that reads at every pane opacity the
  settings allow (0.5 to 0.9).
- The frame (T6) is visible but quiet: noticeable when you look for it,
  not something that competes with the content.
- Text in composed content stays readable at the extremes: opacity 0.5 and
  0.9, Dark and Light, over a light and a dark backdrop.
- On iPhone and iPad, composed text follows the person's text size setting.
- VoiceOver reads composed content in order, and announces the frame's label
  once on entering an agent-authored described interface.

**Judged by the operator at a screen**, in Dark and in Light, with the
described interface beside a native pane of similar content. Light was never
judged in the spike; it must be in slice 1.

## Custom components

| Component | Catalog | Needed by |
| --- | --- | --- |
| Key and value row, if the basic catalog cannot show `json_snapshot`'s two columns at parity (Archie shows which, with a screenshot) | Hudson generic | Slice 1, maybe |
| Status dot | Hudson generic (instruments) | Slice 2. The basic `Icon` cannot be coloured per status |
| Gauge | Hudson generic (instruments) | Slice 2 |
| Excerpt (wraps the native text view) | Nostromo | When first needed, see above |
| PR row | Nostromo | Slice 3 |

**Catalog identity.** Two catalogs besides the basic one: Hudson's generic
instruments catalog, identified by an address under Hudson's public
repository, and Nostromo's own, identified by an address under Nostromo's.
Each is versioned, and a version, once shipped, never changes meaning.
Rejected: one Nostromo catalog holding the instruments, which would leave
Maisie copying them.

**The rule for adding a component.**
1. Show that the basic catalog cannot express it acceptably (a screenshot,
   not an assumption).
2. It is needed by a kind being moved or by a named agent use, not by
   possibility.
3. It goes in Hudson's catalog if it names nothing of Nostromo's; otherwise
   in Nostromo's.
4. It ships on every platform that draws described interfaces, or says what
   older or other renderers show instead.
5. It is judged at a screen in Dark and Light, and its redraws are counted
   (see the evidence gaps).
6. Per-row state lives on the row: a list's selection, unread mark or
   pending state is a value on each row, so a change touches one row, not
   all of them.
7. It never fetches, never opens anything without a tap, and is never an
   approval, decision or consent control.

## Actions and round trips

- **Without leaving the device** (no daemon, no agent turn): scrolling,
  typing, toggling, choosing, moving between tabs, and any change the
  described interface defines for its own data model. These feel like any
  native control.
- **Host intents** (daemon-authored only, for example opening a PR): carried
  out by the daemon with no agent turn. The tapped control shows it was
  pressed at once; the effect (for example the PR's panes opening) is visible
  within half a second on the Mac. The spike's in-process round trip was 80
  to 100 ms.
- **Agent intents**: delivered to the authoring agent within a second. The
  control shows "sent" until the agent updates the described interface or 30
  seconds pass, then returns to normal. A second tap on a control that is
  still "sent" does nothing. If the agent is in the middle of a turn, the
  intent waits and is delivered when the turn ends, like a queued message.
  The answer takes as long as an agent turn does; the rest of the app stays
  usable meanwhile.
- **Failures.** Agent ended: controls are disabled before any tap (see
  State). Intent unknown or refused: the control shows it was not accepted;
  nothing else happens. Device offline: the control does not show "sent", it
  shows that the tap did not leave the device.
- **Which devices may send intents.** Today a document pane's buttons work
  only from the verified Mac app. Host intents keep whatever rule the
  equivalent native action has today. Agent intents carry no authority (T4),
  so they may be sent from any paired device that may see the described
  interface. See open question 3.

## Observe

A2UI reports errors and never success, and "the daemon broadcast it" is not
"the person can see it".

- **Drawn** means: this device has applied this version of the described
  interface to a pane it has materialised, with no renderer errors for that
  version. A pane behind a tab counts as materialised, as it does for panes
  today.
- **In slice 1**, each device's rendered-shape report extends to described
  interfaces: for each pane holding one, the version drawn and the number of
  errors. An agent asking for render state sees, per device, "drawn at
  version N", "drawn with K errors", or "no report" (unknown, never yes).
  Reason for doing it now rather than later: slice 2 lets agents compose, and
  an agent that cannot tell whether its interface drew will push it again
  and again.
- Renderer errors go to the author: to the agent as a notice for
  agent-authored content, to the daemon's log for its own. The person sees a
  small mark on the pane ("2 parts not shown"), not a blank pane.

## Platforms

- **Mac.** An AppKit shell hosting SwiftUI panes. Composed content takes the
  keyboard when its pane is clicked or brought forward and gives it up when
  another pane is (the Hudson rule from #17); Tab moves between its fields;
  scrolling never chains into a neighbouring pane. The spike passed all of
  these; they become criteria.
- **iPhone and iPad.** SwiftUI. Same content as the Mac, subject to T7. Slice
  1 has no intents, so the iPhone's network-peer limits do not bite until
  slice 2.
- **The daemon (Rust).** Emits A2UI for its own described interfaces and
  accepts, checks against the trust rules, stores and relays agents'. Not
  attempted in the spike. What slice 1 must learn and record: whether plain
  JSON handling is enough to emit and check the pinned protocol; how the Rust
  side and the Swift side are proven to agree on one pinned version (shared
  fixtures, as Hudson does for trees); and the size of typical messages for
  `json_snapshot` content.
- **Maisie** is out of scope. What it would later share: the vocabulary, the
  trust rules, the instruments catalog, the observe extension, the replay
  semantics, and the style hooks if its native client is SwiftUI.

## Acceptance criteria

### Slice 1: `json_snapshot` as A2UI

Parity:
- For any `json_snapshot` value an agent can push today, the pane shows the
  same keys and values, in the same order, on Mac and on iPhone/iPad.
- A string value containing markdown link or image syntax is shown as text;
  no link becomes tappable and nothing is loaded (T2).
- No pane that held a `json_snapshot` before the change shows "waiting for
  content…" in a situation where it showed content before.
- `set_pane_content` with a `json_snapshot` is accepted and refused exactly
  as today, except for the new `too_large` limit, which names itself.

Replay and restart (new behaviour):
- An iPhone that connects after an agent pushed a `json_snapshot` shows it
  with no further agent action.
- After the Mac app is quit and relaunched, the pane shows the same content.
- After the daemon restarts, the pane shows the same content.
- After the pane is removed or the focus's panes are reset, the content does
  not come back on any device, nor after a restart.

Observe:
- Render state for a pane holding a `json_snapshot` reports, per device, the
  version drawn and its error count; a device that has not reported shows as
  unknown, never as drawn.

Appearance (judged by the operator at a screen):
- In Dark and in Light, at pane opacity 0.5 and 0.9, the operator judges the
  composed `json_snapshot` to look at least as good as the native view it
  replaces, and to belong in the app.
- No A2UI default card fill, shadow or bordered text field is visible.

No network:
- Rendering, scrolling and attaching to a pane with a `json_snapshot` make no
  network request from the device (checked with a network monitor).

Evidence the spike left open, which slice 1 must measure or close:
- **Unchanged values redrew 7 times, not 1.** Measure on the slice 1 pane
  and on the spike's card: explain the count, or show it is a fixed cost on
  first appearance and that an update to one value redraws no other value.
- **The gauge was not counted.** Every custom component that ships carries a
  redraw count in its test, including the gauge before slice 2.
- **Light appearance was not judged.** Judged as above.
- **Restyling cost was not sized.** Before slice 1 is built, Archie's plan
  states what restyling the card, button, text field and list takes, and the
  plan records how long it actually took afterwards.
- **Whole-model replacement was tested on the card only.** Measure it on the
  slice 1 pane with a list of at least thirty entries.
- **Rust emitting A2UI was not attempted.** Recorded as listed under
  Platforms.

### Slice 2: agent-authored described interfaces (written now, so the rules are fixed first)

- A described interface naming `Modal`, `Video`, `AudioPlayer`, or an
  `Image` with a URL is refused with a reason naming the component or rule,
  and the pane is unchanged.
- A described interface over 500 components or with a data model over 1 MB
  is refused as `too_large`, and the pane is unchanged.
- Every agent-authored described interface is drawn inside a frame naming
  its focus tag, on every device; no content it sends can hide or cover the
  frame or draw outside its pane.
- Tapping a button delivers its intent's name and declared values to the
  authoring agent, and to no other session.
- An intent not declared by the described interface does nothing, the
  control shows it was not accepted, and the agent is told.
- Text typed into a field and not submitted is not present on any other
  device and not in the daemon's stored state.
- A link to a non-`https:` address does nothing when tapped; an `https:`
  link shows its destination host before it is opened.
- A described interface in a sensitive focus never reaches an iPhone, iPad or
  another host; one an agent marks sensitive behaves the same in an
  otherwise ordinary focus.
- When the authoring session ends, the content stays, its controls are
  disabled, and the frame says the agent has ended.
- No approval or decision is ever shown inside a pane.

## In scope

- The trust rules, the vocabulary and the generic/Nostromo split.
- Slice 1 (`json_snapshot`) end to end on Mac and iPhone/iPad.
- The requirements for slices 2 and 3, so the plan for slice 1 does not
  close doors on them.
- The observe extension for described interfaces.
- Restyling the basic catalog for Nostromo, including under frosted panes.

## Out of scope

- Approvals and decisions in any form (decided). Hudson's ask, including the
  question's shape, is the other half of step 5 and has its own document.
- Moving `document`, `ticket`, `pr_conversation`, `code`, `diff`, `text` or
  `terminal`.
- Fred's, Teri's and Mother's native views. They are not pane content kinds;
  whether an agent could later replace them with described interfaces is a
  separate question.
- An origin allowlist for images (T1, rejected for now).
- Writing our own A2UI renderer. That is the fallback only if the official
  one fails, which the spike did not show.
- Moving `loading` and `error` into Hudson's pane state.
- Any web renderer, and Maisie.
- Upgrading A2UI past the pin. An upgrade is its own change, with the
  fixtures re-run.

## Product risks

- **Agents over-compose.** Once a card is easy, agents may fill panes with
  them, and the panes become noise. The tool documentation should say when
  a described interface is the right choice and when the transcript is.
- **Trust by look.** A well-styled agent card looks trustworthy. The frame
  and the "never in a pane" rule only work if the operator learns them; the
  frame must stay visible enough to be learned.
- **Secrets typed anyway.** T9 tells agents not to ask for secrets and the
  person who is asked; it cannot stop a person pasting a key into a field.
  The value then lives in the agent's session like a pasted message would.
- **Two looks during migration.** Until slice 3, the queue is native and
  `json_snapshot` is A2UI. If they diverge visibly, the app looks patched.
  The appearance criteria are meant to catch this.
- **A2UI moves under us.** v0.9 to v1.0 broke catalogs. The pin protects us
  until we choose to move; the cost is that upstream fixes need a deliberate
  upgrade.
- **Persisting agent content.** Surviving a restart means agent-composed
  content, possibly quoting mail or tickets, is now kept on disk where before
  it was not. It is kept with the same protection as the pane store, and
  removed with its pane.

## Questions put to the operator, and his answers

Hammer answered all four on 2026-11-30, each as recommended.

1. **Slice order: `json_snapshot` first, or agent-authored first?**
   **Answer: `json_snapshot` first.** It is parity work, small, and proves
   emission, both renderers, replay and observe before the trust rules are
   under load. The alternative would ship the product reason sooner but put
   the trust rules, intents, the frame and appearance into the first change
   all at once.
2. **Should agent-authored content survive a daemon restart?** **Answer:
   yes, removed only with its pane.** Today's loss on restart is a bug in all
   but name. The alternative (memory only: replay to a late attach but lose
   it on restart) would avoid putting agent content on disk.
3. **May an iPhone or iPad send agent intents?** **Answer: yes, from any
   paired device that may see the described interface,** because an intent
   carries no authority and goes only to the agent that asked. The
   alternative is Mac-only, as document buttons are today, which would make
   composed forms useless away from the desk. This sits beside the device
   Act tier, which governs a device sending messages to a session; the plan
   must say how the two relate.
4. **Is "described interface" the word?** **Answer: yes.** It is the term
   Hudson's prior-art notes already use for A2UI's category, and it cannot be
   mistaken for a layout. "Composed pane" is acceptable in conversation for
   the pane that holds one, never for the tree itself.
