---
node_id: one-focus-screen
title: One focus screen on iPhone and iPad
grain: goal
status: framing
parent_id: null
created: 2026-12-07
updated: 2026-12-18
---
# PRD: One focus screen on iPhone and iPad

**Author:** Ada
**Status:** Decided by the operator (decisions 1 to 22 on 2026-12-08; decision 23, decision 15's consequence and decision 25 on 2026-12-11; decision 24 on 2026-12-18; see "Operator decisions"). Ready for Archie for slices 1 and 2: nothing those two slices need is undecided. Three items outside this document's scope are listed at the end with their owners.
**Source:** the operator approved "One focus screen" as the first larger bet from the iOS UX review of 2026-12-07 (finding H1: two focus screens, never both).
**Builds on, and does not repeat:** `docs/prds/device-chat-and-perri-review.md` (tiers, the three-step grant, the Act session, its bounding rules R1 to R8 and Feature A's criteria A1 to A20, each restated in one line where this document leans on it); `docs/prds/device-approvals.md` and `docs/device-approvals.md` (the approval card and its rules); `docs/prds/session-device-access-unlock-and-indicator.md` and `docs/device-sharing.md` (sharing by default, Share / Keep, kept reasons, built-ins off the phone); `docs/prds/a2ui-adoption.md` (described interfaces, T7 and T10); `docs/prds/apple-watch.md` (the watch reuses the phone's models; "Open on iPhone"); `docs/prds/push-relay.md`; `docs/prds/siri-app-intents.md`.
**Surface:** the iPhone and iPad app, and for slice 2 the daemon on each Mac and the wire between them (see "Dependencies on the daemon and the wire").

> In one paragraph: a focus opens the same screen wherever it is hosted. The
> screen is the conversation plus the focus's panes, as one tab strip with
> **Chat** first. The message box, Stop, question choices and the approval
> card live on Chat and follow today's rules exactly. Panes are read-only.
> A device sees a pane only where it may already read that focus's
> conversation, and only the kinds the operator has allowed to leave a Mac.
> Nothing a device can do is added.

**The app was not run for this document.** Everything under "Today" is read from source and carries a file and line; every citation was verified against `origin/main` at `b2f1ac5d` (2026-12-11). `iOS/` means `iOS/Nostromo/`, `Kit/` means `Shared/NostromoKit/Sources/NostromoKit/`. Checks that need a device are marked **[device]** in the acceptance criteria.

---

## The decision, first

1. **One screen per focus, wherever it is hosted.** Sessions rows, Queue rows, notifications, the watch's "Open on iPhone" and Siri all open it.
2. **Chat and panes share the column as a tab strip, Chat first.** This is the strip the pane screen already has. The strip is hidden when a focus has no panes, so a focus with none looks exactly like today's chat.
3. **Composing, Stop, question choices and the approval card live on the Chat tab only**, under today's tier, sharing and Face ID rules, unchanged. Panes are read-only on a device.
4. **Described-interface, text, file and diff panes of a shared focus leave Sendai and Kobe for his devices**, under the conversation's gate, redacted, held in memory only. Ticket and PR-comment panes, and any kind not named, stay on the host and say so.
5. **The first slice the operator will see needs a daemon and wire change**: panes of a focus on another Mac never leave that Mac today.

---

## Problem

The phone has two focus screens and you never get both.

- A focus hosted on the machine the phone is paired with opens the pane screen: the conversation, a tab strip of panes, described interfaces, an activity line. It cannot type.
- A focus hosted on any other personal Mac opens the chat: message box, Stop, question choices, the approval card. It has no panes.

The operator's phone is paired with Tokyo, which by his own account hosts no sessions. Every focus he opens is on Sendai or Kobe, so he gets the chat every time. The tracker, the diff and the described interface an agent built for him exist on the Mac and do not exist on his phone. The described-interface work for iOS shipped onto a screen he may never have opened.

The split also means two sets of rules. The chat path redacts and caps what it shows, says why a focus is kept, and ends within a second when a focus becomes kept. The pane path does none of those (see "Differences, each decided").

## Audience

One operator. Phone paired with Tokyo; sessions on Sendai and Kobe (both `personal` egress).

- **On the train**, one hand, VPN up, tunnels dropping. He reads what a session did, sends one sentence, answers an approval. He wants to see the checklist or diff the agent put up for him without walking to a Mac, then reply.
- **On the couch with the iPad**, same work, more screen, sometimes a hardware keyboard.
- **A few times a day** he arrives from a notification or the watch with a 15-minute approval clock running. The screen must open on the thing that is waiting.

He has never used the pane screen on his own phone. The first time he sees panes there will be slice 2.

---

## Today (read from `origin/main` at `b2f1ac5d`)

### Which condition selects which screen

There are two routing sites.

| Where | Condition, in order | Opens | Source |
|---|---|---|---|
| Sessions row | `section.host.isPrimary` | Pane screen (`DynamicFocusView`) | `iOS/Views/FocusListView.swift:109-121` |
| | else `section.host.egress == .personal` | Chat (`HostedChatView`) | `FocusListView.swift:125-128`, `:42-44` |
| | else (a `work` host, or egress unknown) | Sheet: "Open this focus on <host>" | `FocusListView.swift:128`, `:38-40`, `:189` |
| Queue approval row | the row is metadata only | Work-host card | `iOS/Views/MergedQueueList.swift:58-59` |
| | the row has a tag and names a host | Chat | `MergedQueueList.swift:62-64` |
| | the row has a tag, no host, and the primary lists that tag | Pane screen | `MergedQueueList.swift:65-70` |
| | the row has no tag (a built-in, or metadata only) | Nothing | `Kit/Store/MergedQueue.swift:184-197` |

"Primary" here means the machine the phone's own connection goes to. Its focuses arrive in frames that name no host; every other Mac's arrive stamped with the host (`Kit/Store/DaemonStore.swift:778-782`, `Kit/Store/HostedContent.swift:76-81`). So: paired machine → pane screen; another personal Mac → chat.

Policy tests hold the split in place: `test_the_satellite_branch_of_the_focus_list_never_reaches_the_primarys_client` (`tests/ios_policy/test_ios_backplane_policy.py:740`), `test_chat_view_bites_on_the_primarys_transcript_and_pane_machinery` and `test_the_chat_view_may_reference_the_new_views_and_none_may_embed_the_primarys_transcript` (`test_ios_hosted_chat_policy.py:476`, `:615`).

### The starting claims, checked

| Claim | Verdict | Evidence |
|---|---|---|
| The pane screen has no message box | True on the paired app. The box and the Stop / Restart / New Session menu draw only when the transport can change state, and the WebSocket transport cannot | `iOS/Views/TranscriptView.swift:118-125`, `:129-151`; `Kit/Transport/DaemonTransport.swift:66` |
| The chat has no panes | True, and not only in the app. The other Mac drops pane content from a routed read; the primary's list of frames it routes back has no layout or pane frame; the Kit discards another Mac's session frames | `src/ipc/uplink.rs:612-615`; `src/ipc/router.rs:595-607`; `DaemonStore.swift:778-780` |
| Tokyo hosts no sessions | The chat PRD says so. Nothing in the daemon enforces it (the only modes are primary and satellite, `src/config.rs:174-181`), and the phone cannot tell | `docs/prds/device-chat-and-perri-review.md`, "Audience" |
| Described interfaces are stranded | True. They are drawn only by the pane surface, which only the pane screen hosts | `iOS/Views/Panes/PaneSurfaceView.swift:79-91`; `iOS/Views/DynamicFocusView.swift:201-229` |
| The read-only tier is called "View" | True in copy (#688); the wire value is still `watch` | `Kit/Act/ActViewModels.swift:294`; `src/ipc/act/mod.rs:105-114` |

### What each screen does today

| | Pane screen (paired machine's focuses) | Chat (another personal Mac's focuses) |
|---|---|---|
| Conversation | Newest 20 turns, secrets redacted, capped, through the same trimming as the routed path (`src/ipc/peer.rs:1531`; `src/ipc/chat_safe.rs:215`; pinned by `tests/tokyo_device_sharing.rs:631`). It was 30 turns, unredacted and uncapped, until PR #695 | Newest 20 turns, secrets redacted, capped (16 KiB a text block, a tool input and a tool output), with "Earlier messages stay on <host>." The primary re-checks what the other Mac sent (`src/ipc/chat_safe.rs:31-47`; `src/ipc/uplink.rs:606-624`; `src/ipc/router.rs:1335`, `:1365`) |
| Reading | Plain turns; replies can be selected and copied since PR #677 (the block view is shared with the chat, `iOS/Views/TranscriptBlocks.swift:320-328`); tool calls as summary lines that never expand, and a background subagent as one plain row (`HostedChatLayout.PlainItem`, `Kit/Store/HostedChatLayout.swift:63-64`; PR #697), pinned by policy tests (`test_transcript_view_bites_on_expandable_tools` and `test_transcript_view_bites_on_expandable_rows_under_the_fold_name`, `tests/ios_policy/test_ios_hosted_chat_policy.py:500`, `:506`); scrolls to the newest on every new turn (`TranscriptView.swift:93-97`) | Copyable replies, drawn as markdown since PR #722 (`iOS/Views/ReplyMarkdownView.swift`); expandable tool lines; a background subagent's work folded into one collapsed row under its Agent call (PR #697); a Latest button with a "new below" dot; holds your place. The transcript is a plain (non-lazy) stack whose place against its content is worked out from geometry, so it can tell "at the end", "scrolled up" and "past the end" apart (`ConversationScroll.place`, `Kit/UI/ConversationScroll.swift:79-90`; PRs #720, #723) (`iOS/Views/HostedChatView.swift:364-385`, `:390`, `:468-491`) |
| Header | Navigation title only; it becomes the frontmost tab's name (`DynamicFocusView.swift:195`) | Host capsule, status line, Stop (`HostedChatView.swift:168-204`) |
| Panes | Tab strip at compact width, side-by-side regions at regular width (`DynamicFocusView.swift:99-111`). Every kind the daemon sends, ticket and PR comments included | None |
| Described interfaces | Shared renderer, native key/value fallback, nothing tappable (`iOS/Views/Panes/DescribedInterfacePaneView.swift:6-8`) | None |
| Terminal pane | A card with the terminal's label and, for a remote shell, its environment name as a red badge. Both are sent and drawn (`src/ipc/protocol.rs:675-683`; `src/terminal/mod.rs:2548-2561`; `PaneSurfaceView.swift:415-441`) | None |
| Activity line and sheet | Yes (`DynamicFocusView.swift:126-128`, `:246-251`) | None; the header's status line instead |
| PR line | Always, including "no PR" (`DynamicFocusView.swift:119`, `:260-264`) | None |
| Message box, Stop, question choices | None | With Act, on an accepted host (`HostedChatView.swift:138-153`, `:187-191`, `:282-288`) |
| Approval card | None. A waiting prompt shows nothing in the conversation | Yes, with "1 of 3" and "Next" rows (`HostedChatView.swift:404-417`) |
| Kept focus | A held card saying why the focus stays, with no share line (that machine has no Share); the read is refused with a typed refusal and its reason, and a live read ends within 2 seconds (`src/ipc/server.rs:3165-3183`, `:6710-6780`; `Kit/Store/TranscriptStore.swift:183-209`; `TranscriptView.swift:113`, `:182-184`; `tests/tokyo_device_sharing.rs:726`, `:879`). It opened to an empty screen until PR #695 | "Kept on <host>: <reason>" card, cached copy removed (`HostedChatView.swift:240-254`; `Kit/Store/HostedChatStore.swift:391-399`) |
| Not current | App banner only | Dimmed, "Not current: last updated 2:41 pm", reason, Try again (`HostedChatView.swift:206-222`, `:467`) |
| Kept on the phone | In memory only: the on-disk cache accepts neither conversations nor panes (`Kit/Store/ContentCache.swift:18-20`) | Last 5 focuses opened, each at most 24 hours, strongest file protection, excluded from backup, wiped on revoke or unpair (the chat PRD's cache rule) |

### Merged since this document was first written, and leaned on below

| What | Where it matters here |
|---|---|
| Paired-machine read parity (PR #695) | Dependency W4, done |
| The welcome feature `device_read_safe_v1` and the Kit's `DaemonStore.pairedMachineReadsAreSafe` (PR #699; `src/ipc/protocol.rs:1247`, `Kit/Store/DaemonStore.swift:323-332`). No screen reads the property yet | Dependency W10, done on the daemon and in the Kit; slice 1 is its first user |
| The approval push: daemon (PR #696), phone (PRs #704, #705). A tapped approval notification is resolved by `ApprovalRoute` (`Kit/Push/ApprovalRoute.swift`) | Dependency W6, done; slice 3 reuses that resolver |
| Pictures in a message: the daemon takes them (PR #702); the message box has an attach button and a tray (PR #706); a screenshot taken inside the app can be offered to a session (PRs #708, #709), and a capture sent to another Mac's session says whose content it shows (PR #711) | The Chat tab's message box; the focus screen must report whose content it shows |
| A background subagent's rows fold into one row; the paired machine's transcript keeps tool rows summary-only (PR #697) | The Chat tab; criterion 11a |
| The chat transcript is a non-lazy stack with a geometry-derived place (PRs #720, #723) | The Chat tab carries it unchanged; the card's visible area depends on the same geometry |
| Agent replies in the hosted chat render as markdown (PR #722). A reply is selectable at two sites: the markdown view (`iOS/Views/ReplyMarkdownView.swift:16`) and the plain-text path the paired machine's transcript uses (`iOS/Views/TranscriptBlocks.swift:327`) | The Chat tab's replies; criterion 11b must narrow both sites |
| The scope filter is a menu in the navigation bar, not a pinned row (PR #717; `iOS/Views/HostScopePicker.swift`) | Sessions and Queue, the screens that open the focus screen; nothing to change here |
| An approval card is handed an empty visible area while anything the chat or the app presents covers it, and a missing or empty area is never "visible" (`Kit/Act/ApprovalEndVisibility.swift:9-13`, `:21-35`; `iOS/Views/ChatCover.swift`) | Invariant 10 builds on this instead of adding a second mechanism |
| A pinned, encrypted link from the phone and from each Mac to the primary (PRs #710, #712, #713) | Was out of scope here as "TLS on the primary"; now built, and nothing in this document depends on it |
| NostromoKit builds for watchOS (PR #689) and the PR checks build it (PR #691); the daemon knows the watch as a device (PRs #701, #707) | Everything this document adds to the Kit must build for watchOS |

**Not merged; the focus screen must not contradict them:** an unread marker on Sessions rows (PR #724, in flight); markers for turns that were injected into a session, and a Focus / All activity choice in the hosted chat (both queued). One line each sits where it matters below.

### Capabilities that exist on only one path (the gap, for Archie)

| Capability | Paired machine's focuses | Another Mac's focuses | Evidence |
|---|---|---|---|
| Pane layout and pane content | Yes | **No path exists** | `src/ipc/uplink.rs:612-615`; `src/ipc/router.rs:595-607` |
| Send, Stop, answer a question, answer an approval | **No path, by documented decision**: "a focus the primary itself hosts gets no card: devices never act on it" | Yes | `docs/device-approvals.md:37-39` (the quoted rule). In code: every Act verb must name a connected personal satellite, `src/ipc/act/primary.rs:279-282`; a device's action "names a focus on a satellite", `src/ipc/peer.rs:1929-1930` |
| Question state, approval stalls, the device gate, approval cards | **None sent** | Yes | `src/ipc/router.rs:603-606` |
| Typed "stays on host" refusal with a kept reason; a read that ends when the focus becomes kept | Yes for the conversation, never marked shareable (since PR #695). The paired machine's pane frames are untouched: a kept focus's later pane frames are filtered one by one and nothing tells the phone to drop what it holds (`src/ipc/server.rs:2110`; pinned by `tests/tokyo_device_sharing.rs:821`) | Yes, within a second | `src/ipc/device_read.rs:72-114` (the one decision both paths use); `src/ipc/server.rs:6726-6780`; `src/ipc/uplink.rs:714-730`, `:3884` |
| Redacted, capped conversation | Yes (since PR #695) | Yes | `src/ipc/peer.rs:1531`; `src/ipc/chat_safe.rs:215` |
| Built-ins refused before a read | Yes: all seven built-in conversations are refused for attach, activity and model reads, while their tabs' frames still flow (since PR #695; `tests/tokyo_device_sharing.rs:494`) | Yes | `src/ipc/device_read.rs:18-23`; `src/ipc/peer.rs:212-217` |
| Protected repositories and the host's transcripts switch checked before a read | No, by the operator's decision of 2026-12-06; a test pins it (`tests/tokyo_device_sharing.rs:809`) | Yes | `src/ipc/device_read.rs:13-17`, `:86-103` |
| Per-session Share / Keep | None: a config key only, hand edit and restart | Yes, from the Mac | `src/ipc/sharing_hub.rs:241-246`; `src/config.rs:572-575` |
| Activity line | Yes | No | The phone keeps only the listed frame kinds from another Mac, and activity is not among them: `Kit/Store/DaemonStore.swift:781-818` |
| PR under review per focus | Yes | Yes, already on the wire | `HostedContent.swift:86-91` |

**The sharing gate, stated exactly.** Both paths ask the same question of the same registry ("is this focus withheld from his devices?"), and on the paired machine a pane frame is withheld exactly when that focus's conversation is (`src/ipc/peer.rs:1126-1136`, `:1508-1515`). That is where the sameness ends:

- Conversation reads now go through one decision on both paths (`src/ipc/device_read.rs:72-114`): built-ins refused, kept sessions refused with their reason, the same redaction and caps. The routed path adds two checks the paired machine does not make for its own sessions, by decision: protected repositories and the host's `share_transcripts` switch. The routed path also drops panes; the paired machine sends them.
- A pane is under **more** rules than the conversation today. Its content carries an author stamp: the author's focus tag and one yes/no bit, `local_only`, set when the content was written if the author's focus was then marked, in a protected repository, or on a `work` host (`src/ipc/protocol.rs:1128-1144`; `src/mcp/tools/pane_scope.rs:80-98`). The bit is judged against the raw marks, not the sharing decision, and it never relaxes. So a focus that is marked but shared has a readable conversation while the panes it wrote itself stay on the Mac. Decision 2 changes this.
- An agent may write panes only in its own focus; a write into another focus is refused unless a test switch in the daemon's config is on (`src/mcp/tools/pane_scope.rs:1-17`). Content the daemon or the Mac app put in a pane carries no stamp at all (`protocol.rs:1133-1136`).

---

## The experience

### Opening a focus

Tapping a focus on Sessions opens **the focus screen**. It looks and behaves the same whether the focus is on Sendai, Kobe or the paired machine. The person can tell which Mac hosts it only from the host's name in the header. A focus on a `work` host is unchanged: it opens the "Open this focus on <host>" sheet and never this screen.

Top to bottom:

1. **Title**: the focus's label. It does not change when the tab changes.
2. **Header**, on every tab: the host's name, one status line ("Thinking", "Running Bash", "Waiting for you", "Waiting for approval on kobe", "Idle", "Stopped unexpectedly"), and **Stop** while a turn runs and this device may send. When the screen is not current, the "Not current" lines sit here.
3. **PR line**, only when the focus has a PR under review.
4. **Tab strip**: **Chat** first, then the focus's panes. Hidden when the focus has no panes.
5. **The frontmost tab's content.**
6. **Bottom**, on Chat only: the message box, or one line saying why there is none. On a pane tab: the activity line where the host sends activity, otherwise nothing.

### How chat and panes share one column (iPhone)

**Decided: the tab strip, Chat first.** It is the strip the pane screen already has, with the conversation as its first tab.

| Option | What it is | What it costs |
|---|---|---|
| **Tab strip, Chat first** (chosen) | One row of tabs under the header; one tap to any pane; a dot on a tab with unseen changes | A pane hides the conversation while you read it. One row of height when panes exist |
| Segmented control, Chat / Panes | Two segments; Panes holds its own strip | Two taps to reach a pane, two rows of chrome, and "Panes" names a container, not what he wants to see |
| Panes in a sheet over the chat | The conversation stays underneath; panes slide up | Feels modal, a half-height sheet is too small for a diff, and a sheet over a running approval clock hides the card |
| Swipe sideways between chat and panes | Pages | Fights the back swipe, row swipes and text selection; nothing shows that pages exist; a stray swipe moves him off an approval card |

Why the strip wins: it is built and tested, it puts the agent's own pane titles on screen, it costs nothing when a focus has no panes, and the tab's unread dot answers "did the agent change that pane" without opening it.

Rules for the strip:

- **Order**: Chat, then the panes in the order the Mac's layout lists them (the existing flattening of regions and tab groups, `Kit/Layout/TabPlan.swift:21-27`).
- **Names**: a pane's own title; otherwise the name of its kind: "Queue", "Diff", "File", "Ticket", "PR comments" (today "Conversation", which would sit beside "Chat"), "Interface" for a described interface, "Terminal", and "Pane" for everything else. The first tab reads **Chat** (today "Repl", `TabPlan.swift:36`). No tab is ever named "View": that is the read-only tier's name (today it is the fallback for eight content kinds and for a pane with no content yet, `TabPlan.swift:37`, `:44-45`). Never a pane id. **A name appears only for a pane whose content is shown.** A pane that stays on its Mac is always the tab "Pane", whatever its title or kind, so the strip never reads "Ticket", "PR comments" or "Queue" for a pane the device may not see.
- **Which tab is in front when the screen opens**: Chat whenever a card this phone may answer is current, a question is open, or he arrived from a notification, a Queue "Needs you" row, the watch or Siri. Otherwise the tab he last had in front for this focus; the first time, Chat.
- **When the agent shows a pane** (the Mac brings it forward): the phone brings that tab forward too, as today, **except** while the message box has the keyboard or an approval card is current. Then the tab gets its dot and nothing moves. This applies to panes whose content is shown; a show aimed at a pane that stays on its Mac changes nothing on the phone (see "A withheld pane's marker is inert").
- **While an approval card is current, nothing but his own tap selects a pane tab**: not a restore, not an agent's show, not a deep link.
- **A waiting approval never moves him.** On a pane tab, the header reads "Waiting for approval on kobe" and the Chat tab shows its dot. Tapping the header line goes to Chat at the card.
- **Chat's dot** shows when a reply, a question or an approval arrived while another tab was in front.
- **Switching tabs** keeps each tab's scroll position, the draft in the message box, and the selected file in a diff. Leaving Chat puts the keyboard away.

### The Chat tab

Everything the chat does today, in the same place and with the same rules: the conversation, tool lines that expand (for a focus on another Mac, in a mode that shows them; see below for the paired machine and for Focus mode), copyable replies, question cards, this device's outgoing messages with their status, stall rows, the approval card, the Latest button, drag to dismiss the keyboard, haptics. "Earlier messages stay on <host>." stays at the top.

The approval card does not move. It stays inline in the conversation, on the Chat tab, and nowhere else. See "The approval card: what stays invariant".

**Tool rows of a focus on the paired machine stay summary-only until that machine says it is safe.** On another Mac's focus a tool call is a one-line summary that expands to its input and output, each already redacted and capped by that Mac. On a focus the paired machine hosts, a tool call stays a one-line summary and does not expand, as on today's pane screen, until the paired machine's welcome carries the feature `device_read_safe_v1`.

**`device_read_safe_v1` (on main since PR #699).** Any daemon whose code contains the paired-machine parity fix announces it in its welcome, unconditionally: it is a property of the code, not a setting (`src/ipc/protocol.rs:1247`; `src/ipc/server.rs:1174`). It means exactly this, for a paired device: every conversation frame the daemon sends for a session it hosts itself has passed the same trimming as a routed chat (20 turns, secrets redacted, size caps); built-in conversations are refused; and a withheld session answers with a typed refusal. NostromoKit exposes one read-only yes/no for the paired machine, `DaemonStore.pairedMachineReadsAreSafe` (`Kit/Store/DaemonStore.swift:323-332`): false from an older daemon, false before the first welcome, and false whenever the phone is not connected to that daemon, the quiet-reconnect window included. **No screen uses it yet. Slice 1 is its first user**, and without it the phone cannot tell an updated daemon from an older one that would hand it whole, unredacted text.

Two things the flag does **not** say, so nothing may be keyed on it for them:

1. **Nothing about routed chats.** Another Mac's conversation was redacted before the parity fix. A focus on another Mac keeps expanding tool rows and copying replies whatever the paired machine announces.
2. **Nothing about panes on the paired machine.** The parity fix did not touch them. W8 and W9 remain open, and no pane behaviour may depend on this flag.

**Replies on a focus the paired machine hosts are copyable on the same condition, and slice 1 is what makes it so.** Today nothing narrows copying: PR #677 made replies selectable in the paired machine's transcript too, because the block view is shared, and no screen reads the yes/no. Slice 1 introduces the narrowing: while the yes/no is false, a reply on a paired-machine focus is shown but cannot be selected or copied. Replies on another Mac's focus stay copyable. The reason: a copy puts text on the clipboard, where it outlives the screen, and until the machine is known to redact, that text may hold a secret. Because the yes/no follows the live connection, copying and expanding on a paired-machine focus are also off while the phone is not connected, like Send and Allow. It takes away something that shipped in PR #677, for a paired-machine focus only, so it is recorded as decision 24.

**Markdown, and what is still to come.** Replies render as markdown on the Chat tab, as in today's chat (PR #722, on main); criteria 11a and 11b apply to the rendered reply as they do to plain text. Queued and to be kept when they land: a Focus / All activity choice for the hosted chat, which stays with the conversation on the Chat tab, and markers on injected turns, drawn there as part of the conversation. **Focus is the phone's default mode** (operator decision, 2026-12-11; the same default as the Mac; hosted chat only at first). In Focus, tool rows are folded away, so everything this document says about tool rows applies where they are shown: in All activity, or in a fold he has opened in Focus. Neither mode is a tab, and neither changes what a pane tab shows. A Sessions row's unread marker (PR #724, in flight) and a tab's dot are different marks for different things: the row's says the focus has something new, the tab's says which tab.

**Pictures in the message box (on main: PRs #702, #706, #708, #709, #711).** The chat's message box has a leading attach button ("Attach a picture": This screen, Choose from Photos, Paste; `iOS/Views/ComposerAttachButton.swift`) and a picture tray above the text field (`iOS/Views/ComposerImageTray.swift`), with thumbnails on the outgoing row and a "1 picture" chip on a turn that carried pictures. Pictures are offered only for a focus on a personal Mac that takes them. On the focus screen:

- The attach button and the tray are part of the message box and **move with it**: on the Chat tab only, and at regular width on iPad in the conversation's region with the box. Never on a pane tab.
- The tray is per focus and in memory, like the draft, and is never written to the phone's storage. It survives a tab switch and a width change as the draft does.
- "This screen" taken from the message box captures the Chat tab, because that is where the button is.
- **The focus screen says whose content it shows**, on every tab, as the chat does today (`.reportsScreen(.chat(host:))`, `iOS/Views/HostedChatView.swift:132`). A pane of a focus is that focus's host's content. The screenshot offer and the line that names whose content a capture shows both depend on it (`Kit/Images/ScreenCaptureEligibility.swift`), and today's pane screen reports nothing.
- The tray makes the message box taller, and a taller box leaves the approval card less visible area (invariant 11).
- Attaching a picture is a send: same tier, same sharing state, same words when not allowed as sending a message (trust table).

### Pane tabs

A pane tab shows one pane, full width, read-only. For a focus on Sendai or Kobe:

| Pane kind | Leaves the Mac? | What the phone shows |
|---|---|---|
| Described interface | **Yes** | The shared renderer. If it cannot draw, the native key/value list. Never a blank pane. Nothing is tappable and nothing is fetched (controls are the A2UI PRD's later slice and need Act under its rule T10, "a device gains no power to reach a session by tapping") |
| Text | **Yes** | The text |
| File | **Yes** | The existing renderer with its anchors and emphasis |
| Diff | **Yes** | The existing renderer, file list and selected file |
| Terminal | The label always; the environment name only from a Mac that shares remote-shell sessions | A card: "Terminal: open on <host>", the terminal's label (his own name for the shell), and the red environment badge only where that Mac has "Also share sessions that have shown remote-shell output" on. Never terminal content |
| Ticket | **No** | "This pane stays on <host>." |
| PR comments | **No** | "This pane stays on <host>." |
| PR queue, document, tracker board, and any kind not named above, including kinds added later | **No** | "This pane stays on <host>." |
| Loading | State only | "Refreshing…", for at most 10 seconds, then "<host> did not send this pane." with **Try again** |
| The Mac reported an error for the pane | The message, redacted and capped like an error line in the conversation | The error text |

**The list of kinds that travel is closed.** A kind is sent only if it is named "Yes" above. A kind this table does not name, and any kind a later version of the daemon adds, stays on the host until the operator decides otherwise. Widening the list (ticket, PR comments, PR queue) is a future decision of his, never a default; until then "No" means no.

**A pane that stays on its Mac** shows as a tab that reads "Pane" with the card "This pane stays on <host>." The phone is told nothing else about it: no title, size, author or kind. What the phone does learn is that a pane is there and where it sits among the others: withheld panes keep their place in the strip and are counted. That much is deliberate (decision 15): he needs to know the Mac has something the phone is not showing, and a count and a position carry no content.

**A withheld pane's marker is inert.** When a withheld pane changes on the Mac is itself a fact about its content, so nothing about the marker may move with it:

- It never shows an unread dot.
- An agent's show never brings it forward, and when an agent shows a withheld pane nothing on the phone changes: no tab moves, no dot appears on it or on any other tab, and nothing names or points at it.
- It has no caption, no freshness or staleness time, and no Try again or refresh control of its own.
- The phone never sends a "drawn" report for it: it received nothing to draw.
- What the device receives for a withheld pane is the same whether or not that pane changed on the Mac, however often it changed.

The marker changes in exactly two cases, both visible by decision 15. When a withheld pane is added, removed or moved, the layout the device receives changes by one marker in that place and nothing else is sent. When a pane crosses between shown and withheld (its focus's sharing changed, its author became kept), the marker replaces the pane or the pane replaces the marker; the phone learns that the pane's standing changed, which the screen has to show, and nothing about why.

**A pane shortened to fit** shows what arrived, cut at a line boundary, and ends with "Shortened. The rest stays on <host>." A described interface that is too large cannot be cut and shows "Too large to show here. Open it on <host>." So does any pane that would take one open of a focus past 1 MiB of pane content: the panes that fit are shown, the rest show that card. Nothing is ever cut or left out without saying so.

**A kind this version of the app does not know** (possible only with a daemon older than slice 2, or newer than this app) shows the raw keys and values under one line: "Shown as raw data. Update Nostromo on this iPhone to see this pane properly."

**Freshness, per pane.** A pane the Mac has marked badly stale shows "stale · as of 2:41 pm" in its corner (as built, `PaneSurfaceView.swift:182-189`). When the whole screen is not current, every tab dims and the header says so; there is no second banner per pane. The phone offers no "refresh this pane": refreshing a pane's source is the agent's or the Mac's action. **Try again** in the header re-reads the conversation and the panes and sends nothing else.

**Not kept on the phone.** Pane content lives in memory while the app runs. It is not written to the phone's storage. Opening a focus with no connection shows the cached conversation, marked not current, and no pane tabs.

**Covered in the app switcher.** When the app leaves the foreground, the focus screen (Chat and panes) is covered, so the system's snapshot shows neither a conversation nor a pane.

### Whose pane it is

Whether a pane of a readable focus reaches a device depends on who put its content there. The device's read asks this **at the moment of the read**, not at the moment the pane was written.

| Who wrote the pane's content | How the host knows | Rule |
|---|---|---|
| **(a) The focus's own agent session** | The recorded origin is an agent, and its author tag is this focus's tag | Follows this focus's sharing decision, exactly as its conversation does. The `local_only` bit stamped at write time is not consulted for the focus's own panes: the question is whether this focus is readable by this device now, with all of today's gates (shared, not kept, not a protected repository, not a `work` host) |
| **(b) Another focus writing into this one** | The recorded origin is an agent, and its author tag is a different focus | Readable only if that author is also readable by this device now, and its `local_only` bit was not set when it wrote. A built-in author always stays. This is A2UI rule T7 (content is as private as the stricter of its pane's focus and its author's focus), unchanged. **Any focus can be the author this way, not only a built-in:** the tools that load or clear a PR in a focus and that show a Huey report write into whatever focus they are pointed at and are stamped with the caller's tag (`src/mcp/tools/perri_mutators.rs:170-185`; `src/mcp/tools/huey.rs:360-379`), so the usual author is an ordinary session such as a coordinator |
| **(c) The operator's own click in the Mac app, or the daemon** (a file or diff he opened himself, a built-in layout's default pane, the terminal card) | The recorded origin is the operator or the daemon | Follows the kind rule and the content-source rule below (decision 20) |
| **Unknown origin** | No origin is recorded, the author tag is empty, or the record cannot be read | Stays on the Mac |

**"No stamp" cannot stand for "the operator or the daemon" today**, so rule (c) needs a recorded origin first. An operator's click, a daemon default and the terminal card all carry no author stamp (`src/mcp/tools/show.rs:144-151`; `src/terminal/mod.rs:2559`). But so does every live pane binding saved before 2026-12-01, when the stamp was added to bindings with no migration (`src/ipc/pane_registry.rs:1525-1536`), even where an agent made the binding; and a live pane's repaint carries its binder's stamp, whatever that is (`src/mcp/pane_sources.rs:206-213`). W1 therefore requires an explicit origin on every pane and binding (an agent with its author, the operator, or the daemon), and a one-time pass that marks today's unstamped bindings as unknown. Unknown stays on the Mac. Such legacy panes clear as they are re-bound or rewritten.

Two consequences, both intended. A focus shared after it wrote its panes shows them from then on; a focus kept after it wrote them stops showing them within 2 seconds. Without the read-time rule the first would show lock cards for ever and the second would keep leaking.

**The content-source rule sits on top, whoever wrote the pane.** A file or diff pane is also judged by where its content comes from: a path in a protected repository (that Mac's list after its exemptions), or outside the focus's own repository, stays on the Mac even when the focus is readable.

### iPad

The iPad is a bigger phone for now: same tabs, same app structure, no list beside the focus. Two things follow width, as they do today:

- **At compact width** (a phone, or an iPad in a narrow window) the screen is exactly the iPhone's.
- **At regular width** the pane screen already lays the Mac's regions side by side (`DynamicFocusView.swift:109-110`). The focus screen keeps that. The conversation's region carries the message box and the approval card; the header spans the top. This is existing behaviour kept, not new iPad design.

**What a later split layout (list beside focus) needs from this design**, so it is not blocked:

- The focus screen must work as a detail column: it may not assume it fills the window or that it was pushed onto a stack.
- A focus is addressed by host and tag from anywhere (the same entry the notification, watch and Siri use).
- Only one chat can be attached at a time today (`DaemonStore.swift`, `openHostedChat`). A list beside a focus is fine with that; two focuses side by side are not. This PRD keeps the limit and does not deepen it.
- Width is read in exactly one place (`test_horizontal_size_class_read_in_exactly_one_file`). Keep it that way.

### What he should not be able to notice, and what he can

**Should not notice: which machine hosts the focus.** Same structure, same controls, same words, same rules, the same time to first content (3 seconds on a healthy connection, the chat PRD's A1).

**May legitimately notice:**

- The host's name in the header, in "Answer it on kobe", in "Kept on kobe". For the paired machine the app says "your Mac" as built ("Answer it on your Mac", `Kit/NeedsYou/ReasonPhrases.swift:105-126`) until that machine sends its own name (W7).
- A host being offline: "kobe is not reachable", "Last seen …".
- A host that keeps a focus or a pane.
- A host that sends no activity: no activity line on pane tabs. The header's status line is always there.
- A focus on the paired machine has no message box: "Sessions on your Mac don't take messages from devices." That is a documented decision.
- A kept focus on the paired machine never says "You can share it from this session on <host>": that machine has no Share or Keep.

---

## Trust and sharing: preserved, and stated

**The rule for this PRD: unifying the screens adds no verb, no tier power and no audience.** Two things change what leaves Sendai and Kobe, by the operator's decisions of 2026-12-08, both for devices that may already read that focus's conversation: described-interface, text, file and diff panes; and a terminal pane's card with its label (and its environment name only where that Mac shares remote-shell sessions).

### The model, as it stands

- **The bounding rules for Act** (the chat PRD's R1 to R8), none changed here: a copied token alone cannot act (R1); every action at most once (R2); rate limits per device (R3); the hosting Mac has the last word (R4); revoke is immediate (R5); granting needs human hands on the device and on the Mac (R6); every device action is in that Mac's Device activity (R7) and labelled with the device where it takes effect (R8).
- **Tiers.** Every paired device is **View**: it reads, and sends only reads. **Act** is granted per device in three human steps (raise, confirm on the device with Face ID, accept on each Mac) and adds exactly: send a message, answer a single-choice question, Stop, and Allow once / Deny on an approval where that Mac has "Approvals from devices" on.
- **Sharing.** A session with no marks is shared with his devices. A marked session is kept unless that Mac has "Share sessions with my devices" on and the mark is one the setting opens, or he clicked **Share with My Devices** on it. **Keep on This Mac** always wins. Sessions that showed production remote-shell output stay kept unless shared one by one or that Mac's remote-shell sub-option is on. Protected repositories are never published to a device. `work` hosts send metadata only.
- **Kept and sensitive focuses never reach a device**: no conversation, no pane, no layout, no tab name, no cached copy. For conversations this holds on both paths (the paired machine's since PR #695). The paired machine's pane frames are untouched by that change: later frames of a kept focus are filtered one by one (`src/ipc/peer.rs:1508-1515`) and nothing tells the phone to drop what it holds. Slice 1 closes that on the phone: see difference 3.
- **Built-in focuses** (Mother, Perri, Fred, Teri, Huey, picks) are not sessions on the phone at all.
- **Device approvals.** The card shows the exact text; Allow needs the text read to the end and Face ID for that answer; one card at a time, oldest first; Deny-only for the "never" table. No batch, no "always allow".
- **The outbound allowlist.** The phone sends thirteen read verbs, six of its own device verbs (push and the drawn report), and six Act verbs of which five are signed (`Kit/Transport/WebSocketClient.swift:46-89`). Everything else is dropped before it reaches the socket.

### Each element of the focus screen: what it needs, what shows instead

| Element | Tier | Sharing and host state required | When not allowed, shown instead |
|---|---|---|---|
| The focus's row on Sessions | View | The host lists it to devices (not built-in, not a protected repository) | No row |
| Opening the focus screen | View | Host egress `personal` | `work` host: the "Open this focus on <host>" sheet |
| Conversation | View | Focus shared; host shares transcripts; not built-in; not a protected repository | "Kept on <host>: <reason>" and, on a Mac that has Share, "You can share it from this session on <host>." Nothing else of the focus |
| Tab strip (how many panes, in what order) | View | Same as the conversation | No strip. A kept focus shows no tabs and no pane count |
| A pane's name, kind, size and author | View | Exactly what that pane's content needs (next row). Never sent for a pane whose content is not | The tab reads "Pane" |
| A pane's content | View | Everything the conversation needs, **and all of**: the kind is described interface, text, file or diff; the author rule ("Whose pane it is"); the content's own source is not a protected repository and, for a file or diff, is inside the focus's repository | The tab reads "Pane" and shows "This pane stays on <host>." |
| Ticket, PR comments, PR queue, document, tracker board, any unnamed or future kind | none | Never from Sendai or Kobe in this PRD | "This pane stays on <host>." |
| Described interface | View | As a pane's content | As a pane's content. Its controls: none on a device in this PRD |
| Terminal card: the label | View | As the conversation | Not shown for a kept focus |
| Terminal card: the environment name | View | As the conversation, **and** that Mac has "Also share sessions that have shown remote-shell output" on | The card without the badge |
| Terminal content | none | Never | n/a |
| Stall row ("Claude wants to run Bash: … Approve it on kobe.") | View | As the conversation | Not shown for a kept focus |
| Header status line | View | As the conversation | Absent for a kept focus |
| PR line | View | As the conversation, and a PR is under review | Absent |
| Activity line and sheet | View | As the conversation, and the host sends activity to devices | Absent |
| Copy a reply | View | As the conversation. On another personal Mac: always. On the paired machine: only while its welcome carries `device_read_safe_v1` (W10) | The reply is shown and cannot be selected or copied. Approval card text is never selectable on any host |
| Expanding a tool row to its input and output | View | As the conversation. On another personal Mac: always. On the paired machine: only while its welcome carries `device_read_safe_v1` (W10) | The one-line summary, which does not expand |
| Message box | **Act** | Not hosted by the paired machine; host accepted this device; the focus's device switch is on; the screen is current; Act session open (Face ID on first send) | One line, as today: "kobe has not accepted this iPhone", "This focus no longer accepts messages from devices", the connection reason, or for View "Answer it on kobe" |
| Attach a picture (button, tray, sending pictures) | **Act** | Exactly as the message box, and the host takes pictures from devices. It is a signed Act send of its own kind, not a new power | No attach button and no tray. Where the message box is replaced by a line, that line stands for both |
| Stop | **Act** | As the message box, and a turn is running | Absent |
| Question choices | **Act** | As the message box; one question, one choice | The card reads "Answer it on <host>" |
| Approval card with Allow once / Deny | **Act** | As the message box, **and**: "Approvals from devices" on at that Mac; not a protected repository after that Mac's exemptions; not steered over the network; this open asked for cards; the prompt is not Deny-only. Face ID for each Allow | The stall row with the reason; or the card with Deny only and the reason |
| PR queue Approve / Load, Restart, close a pane, switch model | none | Never from a paired device | Not drawn |
| New Session | **Act** | iPhone and iPad only, on a personal Mac with "New sessions from devices" on ([new-session-from-devices.md](../new-session-from-devices.md)); amended after this PRD | Not drawn until the phone form ships |

The per-focus device switch gates sending only, never reading: a focus switched off for devices still shows its conversation and panes.

A View device therefore gains pane reading (where it could already read the conversation) and nothing else. An Act device gains the same and nothing else.

**New data classes that leave Sendai and Kobe:** file text, diffs, described-interface content, text panes, agent-authored pane titles, and a terminal's label. **Still not leaving:** ticket text, PR comments, the PR queue as a pane, documents, tracker boards, terminal content.

**Why the narrower set.** Ticket and PR-comment panes hold other people's words and data pulled from Jira and GitHub. The set is easy to widen later and awkward to narrow once he relies on it.

**How much of a pane.** A pane the focus's own agent wrote is a tool input in the transcript, which the chat already shows to the same device, redacted and capped at 16 KiB (`src/ipc/chat_safe.rs:45`). So for a text pane or a described interface the focus wrote, sharing the pane exposes nothing new in kind. **That is not true of a file or diff pane.** Its content is a path the daemon reads, not text in the transcript, and file text and diffs are new data classes (above). For those the real controls are the content-source rule ("Whose pane it is") and the size limits, not the conversation's gate alone. The limits in criteria 47 and 47a are decided (decision 21): this is the one place a device is shown more than the chat would show of the same content, chosen so a diff can be read to the end, and bounded so pane traffic cannot delay approval cards.

### Differences between the two paths today, each decided

| # | Difference today | Decision |
|---|---|---|
| 1 | Conversation trimming: the same on both paths since PR #695 (20 turns, secrets redacted, capped); before it the paired machine sent 30 turns unredacted | **The chat's rule everywhere**, now true in the code. It takes effect on a machine once that daemon is installed there, and the phone cannot yet tell which it is talking to, so on a paired-machine focus tool rows stay summary-only and replies are not copyable until that machine announces `device_read_safe_v1` (W10) |
| 2 | A kept focus says why on both paths since PR #695 (before it, the paired machine's opened to an empty conversation) | **Say why everywhere**: "Kept on <host>: <reason>", with no share hint on a machine that has no Share. The focus screen carries the same card |
| 3 | A focus that becomes kept while open: both paths end the conversation read with a typed refusal, another Mac within a second and the paired machine within 2 seconds (since PR #695). The paired machine's pane frames are untouched, so the phone keeps the panes it already holds | **End it everywhere** within 2 seconds, conversation and panes gone from the phone (the chat PRD's A6, extended to panes). For another Mac's focus: the routed path today and W1 for panes. For a paired-machine focus: **slice 1 adds the phone's half: on that refusal, at open or mid-read, and when the focus leaves the list, the phone drops that focus's layout and panes from memory and shows the kept card.** No further daemon change is needed for this, because the daemon already stops sending the kept focus's pane frames |
| 4 | Built-in conversations are refused on both paths since PR #695 (before it, `mother` and `perri` could be read on the paired machine by a scripted client or an older app). The Queue row for a built-in has no tap target (`MergedQueue.swift:184-197`) | **No built-in opens the focus screen, on any host** (operator decision, 2026-12-05) |
| 5 | Protected repositories and the transcripts switch are checked for another Mac's sessions and not for the paired machine's own | **Left as it is**, by the operator's decision of 2026-12-06 ("not enforced on the primary"). PR #695 deliberately does not add them, and a test pins it |
| 6 | Panes: paired machine only | **The allowed kinds everywhere the conversation is readable**, under the trust table. W1 |
| 7 | The paired machine sends every pane kind for its own focuses, ticket and PR comments included. This is not only hypothetical: a built-in Perri focus running on the primary has its PR-comment and diff panes sent to devices through the carve-out that lets the built-ins' tab data flow (`src/ipc/peer.rs:212-217`, `:454-462`), though the phone draws no screen for them | **The same closed kind list on the paired machine's own path, in slice 2 (W9).** The operator was asked and agreed (decision 22). It applies decision 1's reasoning where the same class of text leaves a Mac today, and it only narrows |
| 8 | Activity line: paired machine only | **Keep it where the host sends activity; do not require it elsewhere.** The header status line covers "what is it doing" on every host |
| 9 | PR line: always present on the pane screen, absent on the chat | **Present on both, only when there is a PR.** The "no PR" line goes |
| 10 | Message box, Stop, choices, approvals: other Macs only | **Stays so** (decision 3) |
| 11 | The pane screen's own send box, Stop / Restart / New Session menu and the PR queue's Approve swipe exist only on the legacy unauthenticated transport (`DaemonTransport.swift:52`; `TranscriptView.swift:118-151`) | **Removed with the pane screen.** The only message box in the app is the signed one |
| 12 | The pane screen follows the bottom on every new turn; the chat holds your place | **The chat's behaviour.** |
| 13 | The pane screen's title changes to the frontmost tab's name; the chat's is the focus | **The focus's label, always.** |
| 14 | A pane whose content never reaches a device shows "waiting for content…" for ever (`PaneSurfaceView.swift:73-74`, `:355`) | **Never.** "This pane stays on <host>." when it is withheld; a 10-second limit otherwise. W2 |
| 15 | Terminal card: the paired machine sends the label and the environment name for every terminal pane of a readable focus, and the phone draws both. No other Mac sends anything about a terminal | **Label always; environment name only from a Mac that has opted in to sharing remote-shell sessions; the same on both paths** (decision 4). For the paired machine this narrows the environment name only; the label and the card stay as they are. For other Macs both are new |

### The approval card: what stays invariant

The card's rules are not loosened or changed here. The unified screen changes what is around the card, not the card. A reviewer should be able to check each of these on the new screen.

*Where it is and how many*

1. The card is drawn in exactly one place: inline in the conversation on the Chat tab. Never on a pane tab, in a sheet, in the header, on Sessions or on Queue.
2. One answerable card at a time, the oldest. A later prompt is a "Next: 2 of 3. Answer the one above first." row that shows no text beyond what the stall row already shows, and has no controls. The current card's header says "1 of 3".
3. No batch answer, no "always allow", no "this session", no note, no notification action, no gesture or dedicated keyboard shortcut that answers. (Full Keyboard Access or Switch Control activating Allow is a tap like any other and still needs Face ID.)
4. A Deny-only card has no Allow control at all, and a reason or value the app does not recognise is treated as Deny-only.

*What it shows*

5. The exact text, never truncated. Text too long to show whole is omitted, with no Allow.
6. What is signed is recomputed from the text actually displayed.
7. All request text and header tokens are forced left to right; hidden characters are drawn as tokens.
8. Card text is never selectable or copyable, and never appears in logs, in either cache (including the 5-focus chat cache), on the pasteboard or in a notification.

*Reading to the end*

9. Allow once stays off until the end of the text has been on screen for one continuous second. The read gate is as built: once a card's text has been read it stays read for that exact text; nothing un-reads it but changed text (`Kit/Act/ReadToEndGate.swift:1-16`). **This PRD does not change it.**
10. "On screen" means inside the visible area of invariant 11 (which the message box and its picture tray reduce). It additionally requires that Chat is the frontmost tab (at regular width: that the end of the text is inside the conversation region's visible frame) and that the app is active. This must **fail closed**:
    - While Chat is not frontmost, the card has an empty visible area, so no part of it can count. The mechanism for "empty area means not visible" is built: a null, infinite or empty area is never visible, and the chat already hands its cards an empty area while a popover, the Photos picker or a dialog covers it (`Kit/Act/ApprovalEndVisibility.swift:21-35`; `iOS/Views/ChatCover.swift`). Slice 1 adds one more reason for the empty area: Chat is not the frontmost tab. Every new thing the focus screen presents over Chat registers as a cover the same way.
    - Leaving Chat interrupts a second in progress; it starts again on return, as it does today when a cover goes away.
    - The end must be inside the visible area on both axes (today only the vertical is checked, `Kit/Act/ApprovalEndVisibility.swift:24-27`).
    - A hidden tab is hidden from accessibility, so VoiceOver focus on a card's last line cannot count while Chat is hidden (that path has no geometry check today, `ApprovalCardView.swift:207-213`).
    - The rule is a pure, tested function in NostromoKit beside the existing visibility rule, not view code, so the watch build and the policy tests see the same rule.
11. The visible area is the conversation's own frame: the header, the tab strip, the PR line, the message box, the keyboard and the strip under the Latest button are all outside it. The message box counts whole, with its attach button and its picture tray: a taller box shrinks the card's visible area, and a card's last line under the tray is not on screen.

*Appearing and answering*

12. A card that becomes current ignores taps for its first second, unconditionally. **Returning to Chat from another tab restarts that one-second guard** and nothing else: the read stays as it was.
13. Face ID for every Allow. Deny needs only the Act session. Cancelling Face ID sends nothing. Leaving the focus screen while Face ID is up signs nothing.
14. After Face ID and before signing, the answer is re-checked, as built (#673, kept by #687; `Kit/Act/HostedChatActions.swift:637-667`). Only the current card can be tapped. The tapped card is signed only if its prompt is still waiting, the same card is still held with the same digest and nonce and still allows Allow, what the phone drew still matches, the gate is open, and its time has not run out. **An older card that arrives during Face ID and takes over as current does not stop the tapped card being signed**: it was current at the tap, it was read, and it is unchanged. Anything else signs nothing and says why ("Answered on kobe", "This request changed: look again", "Timed out on kobe", the gate's own words).
15. Allow is never offered while the link is not really connected, including during a quiet reconnect.
16. While this phone's answer is out, the card stays, read-only, with its outcome ("Allowed from <this phone>"). A withdrawn prompt shows a plain line.
17. No programmatic tab change selects a pane tab while a card is current.
18. Haptics as built, keyed by card: one light tick when a card becomes current **on screen** (Chat frontmost, app active), and this phone's own outcome. A card that became current behind a pane tab gets Chat's dot, and no tick on return. The chat's own send haptics gain no card state.

---

## States

One table for the whole screen. "Bottom of Chat" is the message box or the line in its place.

| State | Header | Chat | Panes | Bottom of Chat |
|---|---|---|---|---|
| Loading, nothing cached | Host | "Loading from kobe…" for at most 10 s | No strip yet | Nothing |
| Shared, View | Host, status | Conversation | Strip and panes, if any | "Answer it on kobe" |
| Shared, Act, accepted | Host, status, Stop while a turn runs | Conversation; choices on questions | Same | Message box |
| Act, host has not accepted | Host, status | Conversation | Same | "kobe has not accepted this iPhone" |
| Act, focus switched off for devices | Host, status | Conversation | Same (reading is not affected) | "This focus no longer accepts messages from devices" |
| Not shared (kept, sensitive) | Host only | "Kept on kobe: <reason>" and, on a Mac with Share, how to share it | No strip, no names | Nothing |
| Becomes kept while open | As above within 2 s | Conversation removed | Panes removed | Nothing |
| Becomes shared while open on the kept card | Host, status | Conversation | Strip and the panes the focus wrote itself | As the tier allows |
| `work` host | The screen never opens: the "Open this focus on <host>" sheet | | | |
| Host offline | "Not current: last updated 2:41 pm" · "kobe is not reachable" · Try again | Last content, dimmed | Last content, dimmed, while the app has it | "kobe is not reachable" |
| No connection to Nostromo | "Not current: last updated 2:41 pm" · "No connection to Nostromo" · Try again | Cached conversation, dimmed | Dimmed if in memory; none after a relaunch | "No connection" |
| Reconnecting quietly (up to 8 s after returning to the app) | Unchanged | **Not dimmed, no banner** | Not dimmed | The box stays with its draft; Send, Stop, choices and Allow / Deny are off, with "Reconnecting…". If the 8 s pass without a link, the "No connection" row above |
| Host did not answer, or is busy | The existing reason and Try again | Last content, dimmed | Same | The same reason |
| A pane is badly stale | Unchanged | Unchanged | "stale · as of 2:41 pm" on that pane | Unchanged |
| A pane stays on its Mac | Unchanged | Unchanged | Tab "Pane": "This pane stays on <host>." | Unchanged |
| A pane was shortened | Unchanged | Unchanged | Content, then "Shortened. The rest stays on <host>." | Unchanged |
| A pane is too large, or the focus is past its 1 MiB of pane content | Unchanged | Unchanged | That tab keeps its name and shows "Too large to show here. Open it on <host>." | Unchanged |
| Empty conversation | Host, "Idle" | "No messages yet." | As usual | As the tier allows |
| No panes | Unchanged | Unchanged | No strip | Unchanged |
| One approval waiting, this phone may answer | "Waiting for approval on kobe" | The card, current. The screen opens on Chat | Chat tab dotted when another tab is in front | Message box; messages sent now show "Queued on kobe" |
| Several approvals waiting | Same | The oldest as the card ("1 of 3"); the rest as "Next: 2 of 3…" rows | Same | Same |
| Approval waiting, this phone may not answer | Same | The stall row with its reason | Same | As the tier allows |
| Question waiting | "Waiting for you" | The question card | Chat tab dotted | Message box |
| Focus on the paired machine | Host, status | Conversation | Panes | "Sessions on your Mac don't take messages from devices." |
| App in the switcher | The screen is covered: no conversation and no pane in the snapshot | | | |

Today, by the code, the chat dims and shows "Not current … No connection to Nostromo" the moment the link drops, including during the app's own quiet reconnect (`DaemonStore.swift`, `openHostedChat`: the chat is fed the real `connected` value). The row above keeps the honesty (nothing can be sent) and drops the flash (criterion 26a).

### Arriving from somewhere else

One entry: "open the focus on <host> with tag <tag>, optionally at what is waiting". Every caller uses it.

**A notification never carries the focus tag**, for any kind. The push vocabulary is closed (`docs/prds/push-relay.md`), and tags are agent-chosen text. The phone learns the tag after the tap, by asking for the item's detail, and is told it only if it is a device that may open that focus. This is built for approvals (daemon: PR #696; phone: PRs #704, #705), and the rule that turns a tap into a place is one pure resolver, `ApprovalRoute` (`Kit/Push/ApprovalRoute.swift`). **Slice 3 reuses that resolver and changes only what its "chat" answer opens**: the focus screen on Chat, in place of today's chat. The rows below restate its rules; where they and the code differ, the code is the contract.

| From | Lands on |
|---|---|
| Sessions row | The focus screen; Chat if a card this phone may answer is current or a question is open, else the last tab (a stall this phone cannot answer does not override the last tab) |
| Queue "Needs you" approval row | Chat, at the current card or the stall row |
| A tapped approval notification, and the detail names a focus | Chat of that focus, at the current card. If the phone does not list that focus yet, it waits a few seconds, then opens the Queue tab. Never another focus |
| A tapped approval notification, no focus named, exactly one session waiting on that host | That session's Chat, at the current card |
| A tapped approval notification, no focus named, several sessions waiting on that host | The Queue tab. Never a guess at which focus |
| A tapped approval notification, no focus named, nothing waiting on that host | The Queue tab when connected; when not connected, nowhere (the tap says it is unavailable). A withdrawal ("no longer needs you") also opens the Queue tab |
| Any tap or link naming a focus on the paired machine, a `work` host, an unknown host or a built-in | Nowhere. A link only navigates to a chat he could open by hand on a personal Mac |
| A tapped Decision notification | The Queue tab, until a decision's detail can name its focus (W6b); then the asking focus's Chat |
| The watch's "Open on iPhone" | Chat of that focus, at the **current** card, with the watch's card marked if it is a "Next" row. The phone never makes a later card current (the Apple Watch PRD's criterion 39 says only that "Open on iPhone" makes the iPhone app open on that card the next time it is opened; invariant 2 is why it cannot be made current) |
| Siri, "Open Cody in Nostromo" | The focus screen (the Siri PRD's criterion 31: the phrase opens the app at that chat, and a locked phone asks to unlock first) |
| The screenshot offer's session picker | Chat of the chosen focus, with the picture in the tray. Nothing is sent without his tap on Send |

If the focus cannot open (kept, `work` host, built-in, host offline with nothing cached, item already resolved), the tap lands on the same words the screen would show for that state, never on a blank screen. The facts sheet a notification opens today (`iOS/Views/PushItemView.swift:21-77`) remains only for "no longer needs you" and "unreachable". Where a Mother job or a PR notification lands is not this PRD's.

Today a tapped approval opens the chat. Slice 3 replaces what the resolver's answer opens with this entry and updates that work's policy tests. It does not fork the resolver.

---

## What moves, what is removed, what must not regress

**Moves onto the focus screen, unchanged in behaviour**

- From the chat: everything. Conversation rendering, expandable tool lines (for focuses on other Macs), "Full output on <host>", copyable replies (#677), the Latest button and its dot, the rule that the strip under the Latest button is not "on screen" for a card, drag to dismiss the keyboard, send and outcome haptics, outgoing rows with Sending / Queued on <host> / Delivered / Not sent and Retry / Copy / Dismiss, the 8,000-character counter, "Slash commands stay on <host>", ⌘Return to send while the box has focus, question cards, Stop and its progress line, stall rows, the approval card and its reader, "1 of 3" and "Next" rows (#681, #687), the kept card with its reason, "Not current" with Try again, the 5-focus 24-hour cache, the draft kept per focus. The picture work: the attach button, the picture tray, thumbnails on the outgoing row and the "1 picture" chip. The collapsed subagent row. The transcript's place rule.
- From the pane screen, **for panes whose content is shown** (a withheld pane's marker has none of these): the tab strip, tab names from the layout, unread dots, the caption under the strip (why the agent showed this pane), honouring the agent's show, every pane renderer with anchors and emphasis, the described-interface renderer with its fallback and its "drawn" report, per-pane staleness, scroll position kept per tab and across a width change, the selected diff file, the activity line and sheet, the PR line, the terminal card with its label, regions at regular width with the fixed divider.

**Removed**

- The pane screen as a separate destination, and the two routing branches.
- "Repl" as a visible word, and "View" as a tab name.
- The always-present "no PR" line.
- The pane screen's unsigned send box, its Stop / Restart / New Session menu, and the PR queue's Approve and Load on the phone (legacy transport only today).
- "waiting for content…" with no end.
- The navigation title changing with the tab.
- The terminal card's environment badge for a Mac that has not opted in to sharing remote-shell sessions.

**Must not regress**

- Every acceptance criterion of the chat PRD's Feature A and of device-approvals slices 0 and 1, on the new screen. In one line each, so this document can be planned alone: opens within 3 seconds with title, host and conversation (A1); replies stream within 2 seconds (A2); the status line matches the Mac (A3); on losing the link it keeps the last content with "Not current" and a plain reason, never an empty view or endless spinner (A4); a kept focus shows the kept card and no text reaches the device (A5); a focus that becomes kept while open stops within 2 seconds and its cached copy is gone (A6); content is redacted and capped at 20 turns and 16 KiB a block, each cut marked (A7); a View device has no box, Stop or choices (A8); an Act device on an accepted host can send (A9); every message ends Delivered, Taken back or Not sent with a reason (A10); no double delivery (A11); no late delivery after 2 minutes (A12); a mid-turn message queues with the Mac's and can be taken back there (A13); it is labelled with the device at the Mac (A14); single-choice questions are answerable and say who answered first (A15); Stop works as Escape and is labelled (A16); the Mac's per-focus switch disables the box within 2 seconds (A17); text only, 8,000 characters (A18); a tool-permission stall shows a control-less card and "Waiting for approval on <host>" (A19); Face ID on the first action of an Act session, ended by backgrounding, lock, Lock or revoke (A20). Device-approvals slice 0: "Waiting for approval" in words on the Sessions row, and a tappable, named "Needs you" row on Queue.
- Every approval card invariant above.
- A focus with no panes looks exactly like today's chat, apart from the PR line.
- Tool rows of a focus on the paired machine stay summary-only and do not expand, until that machine announces `device_read_safe_v1` (W10). The policy test that pins this today for the pane screen's conversation (`test_transcript_view_bites_on_expandable_tools`) is replaced by one that pins it for the focus screen, not dropped.
- Copyable replies (#677), drawn as markdown (#722), on every focus of another Mac, and on a paired-machine focus once that machine announces `device_read_safe_v1` (W10). Before that, a paired-machine focus's replies are not selectable: a deliberate narrowing of what is on main, not a regression.
- The attach button and picture tray: wherever the message box is, they are; the tray stays per focus and in memory; the card's visible area keeps excluding them, and a card under the attach popover or the Photos picker is still handed an empty area.
- A background subagent's work stays one collapsed row under its Agent call (PR #697), on every host.
- The conversation keeps its place rule (PRs #720, #723): at the end it follows, scrolled up it holds, and it is never left blank past its end. Switching tabs and back must not break it.
- The screenshot offer keeps working from the focus screen, and still is not offered over a `work` host's content or the Fred and Teri tabs.
- Nothing about a `work` host changes.
- The watch: the Kit models the watch reuses (stalls, cards, the approvals gate, the approval sequence, the read gate, the Act verbs) keep their meaning. NostromoKit builds for watchOS (PR #689) and the PR checks build it (PR #691), so everything this PRD adds to the Kit must build there too; the fail-closed visibility rule is added beside the existing one and does not change what the watch computes.

### The parked keyboard follow-ups, decided

| Follow-up | Decision |
|---|---|
| 1. At compact width a hidden tab keeps the keyboard after a tab switch | Leaving Chat puts the keyboard away. Returning does not raise it on its own. The draft is kept |
| 2. iPad, regular width: after selecting a tab in another region nothing holds the keyboard | At regular width the conversation's region stays visible, so the box keeps the keyboard when he selects a tab in another region |
| 3. Should the conversation take the keyboard when its tab is selected? | iPhone: no. iPad with a hardware keyboard attached: yes, the box takes focus and no on-screen keyboard appears |
| Tabs from the keyboard | Out of scope here; it belongs with app-wide shortcuts. No dedicated shortcut may answer an approval |

---

## Accessibility

- **Dynamic Type for bars and panes.** The PR line, the activity line, the tab strip, pane text and the staleness footnote follow the text size setting. The two bars stay one line and grow in height with the text; they are never clipped. Code and diff keep a monospaced face and scale with the setting.
- **The PR line.** Shown only when there is a PR.
- **The header at large sizes.** Host, status and Stop do not fit one line at accessibility sizes. The status drops to a second line; Stop keeps a full-size target. Nothing truncates the host's name.
- **Targets.** Tabs, Stop, the activity line, Try again and the Latest button are at least 44 by 44 points.
- **VoiceOver.** Each tab speaks its name, "selected" when in front, and "new content" when dotted. The header status announces a change to "Waiting for approval" or "Waiting for you" once. A hidden tab's content is not reachable, which is also what keeps invariant 10 true.
- **Reduce Motion.** Tab changes and the Latest scroll do not animate.
- **Colour.** A dotted tab is not signalled by colour alone.

---

## Acceptance criteria

Numbered for a reviewer. **[device]** means it can only be checked on an iPhone or iPad. Slice in brackets.

### One screen (slice 1)

1. Tapping a focus hosted on the paired machine and tapping a focus hosted on another personal Mac open screens with the same structure: title, header (host, status), optional PR line, optional tab strip, content, bottom. [S1]
2. A focus with no panes shows no tab strip, and its Chat is today's chat. [S1]
3. The title is the focus's label on every tab. The first tab reads "Chat". No pane id, no "Repl" and no tab named "View" appears anywhere. [S1]
4. A focus on a `work` host still opens the "Open this focus on <host>" sheet and never the focus screen. [S1]
5. A Queue "Needs you" approval row opens the same focus screen on Chat, for a focus on any personal host. A built-in's row still has no tap target. [S1]
6. No built-in focus can be opened in the focus screen from any entry, on any host. [S1]
7. On a View device, no message box, Stop, choice button or Allow / Deny appears on any tab of any focus. [S1]
8. On an Act device, the message box appears only on Chat, and only under the conditions in the trust table; in every other case exactly one line says why. [S1]
8a. The attach button and the picture tray appear exactly where the message box does and nowhere else: on Chat only, and at regular width in the conversation's region. [S1]
8b. On every tab of a focus, a screenshot taken inside the app is offered and labelled as that focus's host's content, exactly as from today's chat; it is not offered from a focus screen the rule would refuse today. [S1] **[device]**
9. A focus on the paired machine shows "Sessions on your Mac don't take messages from devices." in place of the box, on every tier, and never an approval card. [S1]
10. With the legacy transport selected, the focus screen shows no send box, no Stop / Restart / New Session and no Approve. [S1]
11. For a focus on the paired machine, the conversation holds the reader's place when new turns arrive and shows the Latest button when not at the bottom. [S1]
11a. *Applies wherever tool rows are shown: in All activity, or in a fold opened in Focus (the default mode, once that choice ships).* For a focus on the paired machine while the Kit's yes/no is false (its welcome does not carry `device_read_safe_v1`, or the phone is not connected to it), a tool call shows as a one-line summary and cannot be expanded to its input or output, by tap, long-press or VoiceOver action. With the yes/no true, it expands exactly as another Mac's does. A focus on another Mac expands in both cases: its behaviour does not change with what the paired machine announces. [S1]
11b. *Introduced by slice 1; nothing on main narrows copying today.* For a focus on the paired machine while the Kit's yes/no is false, a reply cannot be selected or copied, by long-press, drag, the edit menu or VoiceOver's copy action; nothing of the reply reaches the clipboard. With the yes/no true, replies are copyable as on another Mac. A focus on another Mac is copyable in both cases. Both places a reply can be selected today are narrowed: the markdown view (`iOS/Views/ReplyMarkdownView.swift:16`) and the plain-text path (`iOS/Views/TranscriptBlocks.swift:327`); no third site may be added without the same condition. [S1]
11c. No pane on any host is shown, hidden, named or cut differently because `device_read_safe_v1` is or is not announced. [S1]
12. Opening a kept focus on the paired machine never leaves an empty screen: it shows the kept card with its reason and no share hint. A paired-machine focus that becomes kept while open, or leaves the list, shows the kept card within 2 seconds, and its conversation, layout and panes are gone from the phone's memory. [S1]
13. With the app in the switcher, the snapshot of the focus screen shows no conversation text and no pane content. [S1] **[device]**

### Tabs and keyboard (slice 1)

14. Switching tabs and back keeps each tab's scroll position, the draft, and a diff's selected file. [S1] **[device]**
15. Leaving Chat with the keyboard up puts the keyboard away; returning does not raise it. [S1] **[device]**
16. While the box has the keyboard, an agent showing a pane does not change the frontmost tab; the pane's tab is dotted. [S1] **[device]**
17. While an approval card is current, no agent show, restore or deep link selects a pane tab. Opening the focus from Sessions with a card current opens on Chat even if a pane tab was last in front. [S1]
18. On a pane tab, an arriving approval changes the header to "Waiting for approval on <host>" and dots Chat; tapping the header line goes to Chat at the card. The screen never changes tab by itself. [S1] **[device]**
19. iPad at regular width with a hardware keyboard: selecting a tab in another region leaves the box focused; selecting Chat at compact width focuses the box without raising the on-screen keyboard. [S1] **[device]**
20. iPad: rotating, or resizing the window between compact and regular, loses no scroll position, draft, tab selection or open activity sheet, and reloads nothing. [S1] **[device]**

### The approval card on the new screen (slice 1)

21. A card whose text has not been read never becomes allowable while another tab is in front, however long the screen stays open, by scrolling, by VoiceOver or by the paged reader. [S1] **[device]**
22. The visibility rule fails closed and is testable without a device. Built and kept: a null, infinite or empty visible area means not visible. Added by slice 1: Chat not being the frontmost tab gives the card an empty area; an end marker outside the area horizontally means not visible; an end marker inside on both axes means visible. [S1]
23. Returning to Chat with a waiting card restarts its one-second tap guard. A card already read stays read; a card not yet read still needs its continuous second. [S1] **[device]**
24. A card's last line under the tab strip, the header, the PR line, the box, the keyboard or the Latest button's strip does not count as on screen. At regular width the same holds against the conversation region's frame. [S1] **[device]**
24a. A card's last line under the picture tray does not count as on screen, and a card is not read while the attach popover or the Photos picker is up. [S1] **[device]**
25. With three prompts waiting, exactly one card has text and buttons; the other two are "Next" rows with no text beyond the stall row's; answering the first makes the second the card with a fresh guard and its own read. [S1]
26. During a quiet reconnect and whenever the screen is not current, Allow once, Deny, Send, Stop and choices are off. [S1]
26a. Returning to the app after more than 10 seconds away, with the link coming back inside 8 seconds: the focus screen does not dim and shows no "Not current" line at any point. [S1] **[device]**
27. No dedicated key, shortcut, swipe or long-press answers a card. Card text cannot be selected. Activating Allow through Full Keyboard Access or Switch Control behaves as a tap and still asks Face ID. [S1]
28. Leaving the focus screen, or the app, while Face ID is up for an Allow sends nothing. [S1] **[device]**
29. A card that became current behind a pane tab produces no haptic on return to Chat. [S1] **[device]**
30. Every slice 1 criterion of the device-approvals PRD (S1.1 to S1.12) passes on the focus screen. Restated here so this document can be planned alone: the card appears only with that Mac's switch on, else the stall row with the reason (S1.1); full text and working directory, never truncated, hidden characters drawn as tokens (S1.2); Deny-only rows show Deny and a reason (S1.3); Allow is off until the end of the text has been on screen (S1.4); Face ID for each Allow, none extra for Deny (S1.5); an Allow for changed or replaced text is refused (S1.6); a replayed, late (over 1 minute) or timed-out answer is refused (S1.7); phone and Mac answering together, exactly one takes effect and the other says who (S1.8); the Mac shows "Allowed from iPhone" and logs it (S1.9); no "this session", "always allow", note, stop or batch on a device (S1.10); a prompt in a focus the device cannot send to is not answerable and says why (S1.11); a copied token alone cannot answer (S1.12). [S1]

### Panes for focuses on other Macs (slice 2)

*Which kinds*

31. For a focus on Sendai or Kobe that the device may read, its described-interface, text, file and diff panes appear in the Mac's order, with the Mac's names, within 3 seconds of opening on a healthy connection. [S2]
32. A described interface an agent put up on Kobe draws on the phone in that focus's tab, with the message box one tap away on Chat. [S2] **[device]**
33. A ticket pane and a PR-comments pane of the same focus each show as a tab named "Pane" with "This pane stays on <host>.", and a scripted client holding the device's token receives none of their content, title, size, author or kind. [S2]
33a. A withheld pane's marker is inert, checked with a scripted client holding the device's token: with a ticket pane changing on the Mac ten times, being refreshed, going stale, and being shown by an agent, the frames the client receives are byte-for-byte the same as when that pane did not change at all. On the phone its tab shows no dot, is not brought forward, and has no caption, no stale time and no control; no other tab gains a dot because of it; and the phone sends no "drawn" report naming it. [S2]
33b. Adding or removing a withheld pane on the Mac changes the layout the device receives by exactly one marker in that pane's place, and sends nothing else. A pane that becomes withheld is replaced by a marker within 2 seconds and its content is gone from the phone's memory; one that becomes shown replaces its marker. [S2]
34. The same holds for a PR queue pane, a document pane, a tracker board, and a pane of a kind the host's daemon knows and this list does not name: a kind added to the daemon later is not sent until the list is changed on purpose. [S2]
35. A terminal pane shows "Terminal: open on <host>" and the terminal's label. The environment badge appears only when that Mac has "Also share sessions that have shown remote-shell output" on; with it off, no environment name reaches the device. This holds for a focus on the paired machine too. No terminal content reaches a device on any host. [S2]

*Whose pane*

36. A pane the focus's own agent wrote is readable exactly when the focus's conversation is: a marked focus that is shared shows its own panes. [S2]
37. A focus shared after it wrote its panes shows them without the panes being rewritten. A focus kept after it wrote them stops showing them within 2 seconds. [S2]
38. A pane holding content written from a different focus is readable only if that author is readable by this device now and was not kept when it wrote; content written by a built-in never reaches the device. [S2]
39. A pane of unknown origin stays on the Mac: no origin recorded, an empty author tag, or an unstamped binding. Every pane and binding that is unstamped at the upgrade becomes unknown, whoever made it and whenever (an agent's from before stamps existed, and the operator's and the daemon's from any date), and does not reach a device until it is re-bound or rewritten with a recorded origin. [S2]
40. A pane of a readable focus whose recorded origin is the operator (a file or diff he opened himself in the Mac app) or the daemon follows criteria 31 to 35 and 41. [S2]
41. A file or diff pane showing a path in a protected repository, or outside the focus's own repository, stays on the Mac even when the focus is readable. [S2]

*The gate over time*

42. A shown pane changing on the Mac changes on the phone within 2 seconds while the screen is open, and dots its tab when not in front. A withheld pane changing on the Mac changes nothing on the phone (criterion 33a). [S2]
43. No layout, pane name or pane content of a kept, sensitive, built-in or protected-repository focus reaches the device, checked with a scripted client: not at open, not after the focus becomes kept, not from a primary whose list is stale. [S2]
44. A focus that becomes kept while open: within 2 seconds the strip and every pane are gone from the screen and from the phone's memory, with the kept card in their place. The same happens when the host stops listing the focus, and on unpair or revoke. [S2]
45. A host with transcripts switched off sends no panes. A `work` host sends none. A focus switched off for device messages still shows its panes. [S2]

*Safety and size*

46. Every string of a pane, titles and terminal labels included, is redacted with the host's secret redactor before it leaves; titles and labels are bounded like focus labels. [S2]
47. Size. Two limits are on a pane's text after redaction: a file or diff pane carries at most 256 KiB of text; a text pane and each string of a described interface at most 16 KiB. Three are on the frame as sent, JSON escaping included: a described interface at most 256 KiB in total; any one pane frame at most 1 MiB; one open of one focus at most 1 MiB of pane content. A pane within its text limit that would exceed 1 MiB once escaped is shortened further. A shortened pane ends with "Shortened. The rest stays on <host>." A described interface over its limit, and any pane beyond the focus's 1 MiB, shows "Too large to show here. Open it on <host>." Nothing is cut or left out without saying so. [S2]
47a. A pane that repaints quickly reaches the device at most once a second, latest content wins, and an unchanged repaint is not sent again. Pane traffic does not hold up a card: with 20 pane repaints of 256 KiB each queued on a Mac's uplink, an approval card frame queued after them is delivered within 2 seconds of being queued, measured in a daemon test with an injected clock. (20 and 2 seconds are starting values chosen against the uplink's 256-frame queue, `src/ipc/uplink.rs:85`; the planner confirms them.) [S2]
48. Pane content reaches only the device that opened the focus, only while it has it open. The primary keeps none of it and replays none of it to another device or a later connection, and passes on nothing the host's own redaction would still change. [S2]
49. No pane shows "Refreshing…" or "waiting for content…" for more than 10 seconds. [S2]
50. A View device sees panes wherever it can read the conversation. No pane offers any control that changes anything on a Mac, on either tier. [S2]
51. With no connection at launch, a cached conversation shows as not current and no pane tabs appear; nothing of a pane is found in the app's storage. [S2]
52. The phone sends no new verb that changes state. Any verb added to ask for panes is a read, and the phone's allowlist still equals the daemon's. [S2]
53. A focus on the paired machine shows the same closed list of pane kinds as any other host: its ticket, PR-comment and PR-queue panes read "This pane stays on <host>.", and a scripted client holding the device's token receives none of their content for any focus there, a built-in's included. Its other panes show as before slice 2, apart from the environment badge (criterion 35). [S2]

### Arriving at the item (slice 3)

54. Tapping an approval notification whose detail names a focus opens that focus's Chat at the current card, in at most one tap after unlock. [S3] **[device]**
55. Tapping one whose detail names no focus: with exactly one session waiting on that host it opens that session's Chat; with several, or with none while connected, it opens the Queue tab. The outcome for every input is the one `ApprovalRoute` gives today; slice 3 adds no rule to it. A tapped decision notification opens the Queue tab until W6b lands. [S3] **[device]**
56. No notification payload, relay body or log line contains a focus tag (the approval push's own criterion; S3 must not weaken it). [S3]
57. A tap for a focus that cannot open lands on that state's words, never on a blank screen. [S3]
58. *Applies when the watch's "Open on iPhone" and Siri's "Open Cody in Nostromo" exist; neither is a dependency of slice 3.* Each lands through the same entry: the watch's on Chat at the current card (if the watch's card is a "Next" row there, it is marked and not made current), Siri's on the focus screen. [with that work]

### Text size and bars (slice 4)

59. At the largest accessibility text size the header, PR line, activity line, tab strip and every pane kind show their text unclipped; the two bars stay one line. [S4] **[device]**
60. The PR line is absent when the focus has no PR. [S4]
61. Stop, tabs, the activity line, Try again and Latest are each at least 44 by 44 points. [S4] **[device]**
62. VoiceOver reads a tab as name, selected, new content, and reaches no content of a hidden tab. [S4] **[device]**

### Focuses on the paired machine, reading (slice 5, not scheduled)

63. Stall rows, read-only question cards and "Waiting for approval on your Mac" appear for a focus on the paired machine. [S5]

### Policy tests this PRD changes (name them in the plan)

Source-scanning tests in `tests/ios_policy/` pin today's split and several of the behaviours above. These need a deliberate edit, each with its "bites" companion:

- `test_ios_backplane_policy.py`: `test_the_satellite_branch_of_the_focus_list_never_reaches_the_primarys_client` (:740) is rewritten to "one destination; the `work` sheet survives". `test_every_state_changing_control_is_behind_can_mutate` (:551) loses the legacy controls. `test_the_phone_allow_list_equals_the_daemons_network_allowed` (:329) and `test_the_paired_device_set_is_exactly_the_push_verbs_and_the_drawn_report` (:332) change only if slice 2 adds a read.
- `test_ios_hosted_chat_policy.py`: `test_chat_view_bites_on_the_primarys_transcript_and_pane_machinery` (:476), `test_the_chat_view_may_reference_the_new_views_and_none_may_embed_the_primarys_transcript` (:615), `test_focus_list_bites_when_the_chat_check_is_wrong` (:516), `test_transcript_view_bites_on_expandable_tools` and `test_transcript_view_bites_on_expandable_rows_under_the_fold_name` (:500, :506, replaced by the same rule for a paired-machine focus on the focus screen; criterion 11a), `test_focus_list_bites_when_the_sheet_is_dropped` (:524, must keep biting), `test_the_chat_store_sends_only_attach_and_detach_naming_the_host` (:145, reads only), `test_text_input_is_allowed_only_in_the_composer` (:543, becomes true of the whole app).
- `test_ios_act_view_rules.py`: `test_the_composer_is_drawn_only_when_the_device_may_send` (:988), `test_the_stall_card_has_no_hidden_action_and_is_drawn_with_none` (:983), `test_the_pasteboard_is_touched_only_by_the_explicit_copy_action` (:1014) must hold on the new screen. The rule in this file that every cover is registered (`iOS/Views/ChatCover.swift`) extends to whatever the focus screen presents.
- `test_ios_conversation_rules.py` (:393-403; `test_an_assistant_reply_can_be_selected` becomes "selectable on a routed focus, and on a paired-machine focus only with `device_read_safe_v1`"; `tests/ios_policy/test_ios_reply_markdown_policy.py` gains the same condition for the markdown view) and `test_ios_approval_card_wiring.py` (:97, :101): unchanged in meaning; their scan targets move with the conversation. New checks belong here for invariants 1, 10, 12 and 17, and a check that every site that draws the card supplies a visible area.
- `test_ios_view_policy.py`: `test_ticker_bar_has_a_fixed_single_line_height` (:3612) and `test_pr_label_bar_has_a_fixed_height` (:3840) become "one line, height scales"; `test_pr_label_bar_wired_into_dynamic_focus_view` (:3844) and `test_ticker_survives_the_rewrite` (:3692) follow differences 8 and 9; `test_transcriptview_autoscroll_still_keys_on_turns_count` (:3620) retires with the old conversation view; `test_horizontal_size_class_read_in_exactly_one_file` (:3700), `test_streams_sheet_presented_from_focus_view` (:3632), `test_no_sheet_presented_from_inside_a_region` (:3712), `test_no_frontmost_tab_state_in_view` (:3678), `test_no_pane_id_visible_via_capitalized` (:3660) and `test_no_default_arm_in_a_panecontentwire_switch` (:3588) keep their meaning with new file names.
- Kit tests that pin the "Repl", "Conversation" and "View" tab names change with the copy; the visibility rule gains its own Kit tests.
- The approval push's phone-side policy tests (slice 3): the resolver's own tests stay as they are; only what a "chat" answer opens changes.

---

## Slices

| Slice | What ships | What the operator sees | Owner | Depends on |
|---|---|---|---|---|
| **S1 One screen** | One destination for every focus; header, tabs, Chat rules, keyboard decisions, card invariants with the fail-closed visibility rule; the app-switcher cover; legacy controls, "Repl" and "View" tab names gone; the phone drops a paired-machine focus's layout and panes when its read is refused. **Until W9 lands in slice 2, a focus on the paired machine still shows its ticket and PR-comment panes as it does today** | With Tokyo as primary and no sessions there: almost nothing new. It is the groundwork | App and Kit | Paired-machine read parity (PR #695): met in the code. It takes effect on a machine once that daemon is installed there; the phone tells by `device_read_safe_v1` (W10, on main), and slice 1 is the first screen to read it: while it is false, on a paired-machine focus tool rows stay summary-only and replies are not copyable. The policy-test edits above |
| **S2 Panes for focuses on other Macs** | Described-interface, text, file and diff panes and the terminal card on Sendai's and Kobe's focuses; the rest as "stays on <host>" | The whole point: the checklist or diff, and a box to reply in, one tap apart | Daemon and wire (W1, W2, W8, W9; W3 optional); then app and Kit | S1 |
| **S3 Arrive at the item** | Notification, watch and Siri taps land on the focus screen | A tapped approval notification opens the card | App and Kit | S1. The approval push is on main (PRs #696, #704, #705); slice 3 reuses its resolver, `ApprovalRoute`. For the decision row to open the focus: W6b (daemon, unplanned); until then it opens Queue. Not dependencies: the watch's "Open on iPhone" and Siri's phrase use this entry when they ship (criterion 58) |
| **S4 Text size and bars** | Dynamic Type for bars and panes, the PR line rule, header at large sizes, targets, VoiceOver on tabs | Readable at his text size | App only | S1 |
| **S5 Paired-machine reading, the rest** | Stall rows, read-only questions and the waiting status for a focus the paired machine hosts | Nothing, unless a primary of his hosts sessions | Daemon (W4b); then app | **Not scheduled** (decision 3). S1 |

Sending to a focus the paired machine hosts is not a slice of this PRD (decision 3).

**S1 and the picture work.** S1 and the job that adds the attach button and tray to the message box may land in either order. Whichever lands second follows the other's structure: the button and the tray are two small, self-contained views that travel with the message box.

There is no app-only slice that puts panes in front of the operator: the content never leaves Sendai or Kobe today. S1 and S2 can land together; S1 is still the right first job because it settles the card invariants before any new content arrives beside the card.

## Dependencies on the daemon and the wire

Stated as what must become true, not how.

| # | What must become true | Needed by | Today |
|---|---|---|---|
| **W1** | A device that has a shared focus on another personal Mac open also receives that focus's pane layout and the content of its allowed panes, live, naming the host. **The layout a device receives names only the panes whose content it is sent:** title, kind and anything else about a pane travel with that pane's content or not at all. For every other pane the layout carries one nameless, kindless marker in the pane's place (W2), so the device learns how many panes there are and in what order, and nothing else. **Kinds:** described interface, text, file, diff, and the terminal card; a closed list held by the host, so an unnamed or later kind is not sent. **Delivery:** to that one device, as part of that open, like the conversation; never broadcast, never kept or replayed by the primary. **Gates, all of them, at every moment** (open, each update, on becoming kept, with a stale primary list): the device's own sharing view; kept by him; built-ins; the host's transcripts switch; never from a `work` host; protected repositories after that Mac's exemptions, judged by the content's own source as well as by the focus; for a file or diff, the path is inside the focus's repository. **Origin and author, judged at read time (decisions 2 and 20):** every pane and every live binding records its origin (an agent with its author, the operator, or the daemon); a one-time pass marks today's unstamped bindings unknown; the origin decides which rule in "Whose pane it is" applies; for the focus's own panes the write-time `local_only` bit is not consulted; unknown stays. **Safety:** every string redacted, titles and labels included and bounded; the size and repaint limits of criteria 47 and 47a (decision 21), measured on the frame as sent, with a visible "shortened" marker; applying the redaction twice changes nothing; the primary independently drops anything the redaction would still change, as it does for conversations (`src/ipc/router.rs:1335`, `:1365`). **Ends** on: a kept refusal, the host no longer listing the focus (`docs/device-sharing.md:148-151`), unpair or revoke | S2 | No path: `src/ipc/uplink.rs:612-615`, `src/ipc/router.rs:595-607`, `:547-548`; the Kit discards them, `DaemonStore.swift:778-780`. Author stamp: `src/ipc/protocol.rs:1128-1144`, set at `src/mcp/tools/pane_scope.rs:80-98`, judged at `src/ipc/peer.rs:1108-1111`, `:1499-1506` |
| **W2** | A device can tell "this pane stays on its Mac" from "this pane has not arrived yet". The marker is sent only inside a focus the device may read and says nothing about the pane: no title, size, author or kind. It holds the pane's place in the layout, so count and order are visible and nothing else is. **The marker is inert:** a change to a withheld pane's content, freshness, staleness or author, a refresh of it, and an agent's show aimed at it, send the device nothing, and the layout the device receives never names a withheld pane as the one to bring forward. The device is sent a new layout only when a marker is added, removed or moved, or when a pane crosses between shown and withheld. No "drawn" report is accepted or expected for a marker | S2 (and it fixes the paired machine today) | A withheld pane frame is simply not sent, `src/ipc/peer.rs:1096-1111`, `:1508-1515` |
| **W3** | The phone's "drawn" report for a described interface on another Mac reaches that Mac. Shown panes only; never for a withheld pane's marker. Optional: without it the agent sees "no report", which the A2UI PRD defines as unknown, never drawn | S2, optional | Sent for the paired machine's panes only; whether it is routed is not established |
| **W4** | *Done: PR #695, on main.* For a focus the paired machine hosts, a device's conversation read gets the routed path's redaction and caps; all seven built-in conversations are refused for attach, activity and model reads while their tabs' frames still flow; a kept session answers with a typed refusal and its reason, never marked shareable; a live read ends within 2 seconds; and the phone shows the held state. Deliberately not included, each pinned by a test: protected repositories and the transcripts switch on the primary's own sessions (operator decision, 2026-12-06), and any change to the paired machine's pane frames (so W8, W9 and slice 1's phone-side rule stand as written) | Was the prerequisite of S1's paired-machine half | `src/ipc/device_read.rs:72-114`; `src/ipc/server.rs:3165-3183`, `:6710-6780`; `src/ipc/peer.rs:1531`; `Kit/Store/TranscriptStore.swift:183-209`; `tests/tokyo_device_sharing.rs:494`, `:631`, `:726`, `:809`, `:821`, `:879` |
| **W4b** | For a focus the paired machine hosts, a device also learns of approval stalls and question states, read-only | S5, not scheduled | None sent |
| **W5** | Intentionally unused. It was "Act verbs on a focus the paired machine hosts", removed by decision 3 | n/a | n/a |
| **W6** | *Done: PRs #696 (daemon), #704 and #705 (phone), on main.* For approvals, the tag reaches an eligible device only in the detail it asks for after a tap, never in a notification, and `ApprovalRoute` turns the answer into a place | S3 reuses the resolver | `Kit/Push/ApprovalRoute.swift`; the push kinds now include Approval, `src/push/wire.rs:55-62`; a waiting item still carries no tag, `:231-238` |
| **W6b** | The same for the Decision kind: a decision's detail names its focus to an eligible device. **Unplanned: no open PR covers it.** Until it lands a tapped decision notification opens the Queue tab | S3's decision row only | Not built |
| **W7** | The paired machine tells the phone its own name, so nothing says "This Mac" or "your Mac" for a Linux box | Small, can follow | `iOS/Views/HostScopePicker.swift:15-17` |
| **W8** | A terminal pane's environment name reaches a device only from a Mac that has "Also share sessions that have shown remote-shell output" on (`also_share_remote_shell_sessions`, `src/config.rs:504-506`); the label always, passed through the same redaction as other text a device may be shown, and bounded, on the paired machine's path too. The same on both paths | S2 | The paired machine sends both unconditionally (`src/terminal/mod.rs:2548-2561`); other Macs send neither |
| **W9** | The paired machine's own path sends a device only the closed list of pane kinds (described interface, text, file, diff, the terminal card), for every focus it hosts, including a built-in's panes that flow through the tab-data carve-out; W2's marker stands in for the rest. Decided by the operator (decision 22); it only narrows what is sent. Kept apart from W8 because it is a different rule (which kinds) on the same path | S2 | Every kind is sent, `src/ipc/peer.rs:1126-1136`; built-ins' panes through `:212-217`, `:454-462` |
| **W10** | *Done on the daemon and in the Kit: PR #699, on main. Not yet used by any screen.* The welcome carries the feature `device_read_safe_v1`, announced unconditionally by any daemon whose code contains the paired-machine parity fix. Meaning, for a paired device: every conversation frame the daemon sends for a session it hosts itself has passed the chat-safe trimming (20 turns, secret redaction, size caps); built-in conversations are refused; a withheld session answers with a typed refusal. NostromoKit exposes a read-only yes/no for the paired machine, false when the feature is absent or the phone is not connected. It says nothing about routed chats and nothing about panes on the paired machine; nothing for either may be keyed on it | Slice 1 keys two things on it for a paired-machine focus, and is the first to do so: expanding tool rows (criterion 11a) and selecting or copying replies (criterion 11b) | `src/ipc/protocol.rs:1247`; `src/ipc/server.rs:1174`; `Kit/Store/DaemonStore.swift:323-332` |

Not a dependency, listed so it is not assumed: Act verbs on a focus the paired machine hosts (decision 3); activity from other Macs; per-session Share / Keep on a primary.

---

## In scope

- The one focus screen on iPhone and iPad, its tabs, header, states and entries.
- Read-only described-interface, text, file and diff panes, and the terminal card, for every focus a device may read on any personal host.
- The trust table and the approval-card invariants as checkable criteria, including the fail-closed visibility rule and the app-switcher cover.
- Removing the pane screen's separate destination and its legacy-only controls.
- The parked keyboard follow-ups, Dynamic Type for bars and panes, the PR line rule.
- The entry that notifications, the watch and Siri land through.

## Out of scope

- Ticket, PR-comment and PR-queue panes from Sendai or Kobe, and any pane kind not named as travelling. Widening is a future decision of the operator's.
- Any new device power: no pane actions, no described-interface controls (A2UI later slices), no PR Approve or Load, no Perri review actions, no Restart / New Session, no creating sessions.
- Any loosening of the approval card's rules, text, timings, read gate, or the Deny-only table. Three invariants are tightened, each decided and in scope: 10 (not on screen unless Chat is in front; fail closed; decision 23), 12 (the tap guard restarts on return to Chat; decision 6) and 13 (leaving during Face ID signs nothing; decision 8). Nothing else about the card changes.
- Sending, Stop, answers or approvals on a focus the paired machine hosts. It reverses a documented decision and needs a new trust decision and its own PRD: a host with no operator app has no person-only way to accept a device, switch a focus off or turn on "Approvals from devices".
- The approval push and its resolver, and paired-machine read parity: both are on main and are used here, not changed.
- The Sessions rows' unread marker (PR #724, in flight), and injected-turn markers and the Focus / All activity choice in the hosted chat (queued). The Chat tab carries the last two when they land. (Markdown in replies is on main, PR #722, and is carried as built.)
- The rest of "Send this screen" (on main): the offer shown after an ordinary iOS screenshot inside the app, its session picker and its Settings switch. They are app-level, above every tab, not part of the focus screen, and are not offered on the Fred and Teri tabs. The focus screen draws none of it; it only reports whose content it shows (criterion 8b), and the picker's result arrives through the same entry as every other caller (the focus on Chat, with the picture in the tray).
- The Sessions list: its order, a "Needs you" section, state in words.
- An in-app "needs you" line across tabs, "Answer it here" on Queue, where Mother and PR notifications land.
- List beside focus on iPad, a second window, two focuses side by side, app-wide keyboard shortcuts.
- Pane content stored on the phone; an offline pane cache.
- Activity from other Macs.
- Terminal content on a device, ever.
- Anything on a `work` host.
- The watch's own screens. The watch shows no panes.

## Product risks

- **More of his work on a phone screen.** A file or a diff in a pane is source text on a train, and more of it than the transcript shows. The levers: the closed kind list, the size limits, the content-source rule, Keep on This Mac, the per-host transcripts switch, the app-switcher cover.
- **Lock cards where he expects content.** Ticket and PR-comment tabs will say "This pane stays on kobe" on sessions he can otherwise read fully. That is the chosen cost of starting narrow; if it grates, widening is one decision.
- **Reflex approvals get easier to trigger by accident, not easier to give.** More to tap around a card means more ways to be elsewhere when it arrives. The invariants are the bound. Watch Device activity for Allows under 2 seconds.
- **The pane hides the question.** He reads a described interface on a pane tab and does not see that the agent asked something. The header line and Chat's dot are the answer; if he misses them in practice, the next step is an in-app "needs you" line, not auto-switching tabs.
- **First sight is late.** He has not used the pane screen. Renderers for diff and code on a phone have had no eyes on them. S2 will be the first real test of them.
- **A quiet S1.** Groundwork that shows him nothing invites skipping the device checks. Criteria 21 to 29 need a device before S2 puts content beside the card.
- **Agent-authored tab names and captions** are text an agent chose, shown next to a message box. They are labels, never instructions, and never styled like system text.

## Promised, not built; built, not promised

**Promised, not built** (elsewhere; this PRD does not build them, and names where it touches them)

- "Open on iPhone" (apple-watch 39) and "Open Cody in Nostromo" (siri 31). Slice 3 defines where each lands.
- Controls inside described interfaces on a device (A2UI slice 2, T10).
- A cover over the app-switcher snapshot of the chat. Taken into S1.
- Perri review actions on the device (chat PRD phases 3 and 4).

**Built, not promised**

- The paired machine sends a terminal pane's label and remote-shell environment name to a device. Decision 4 keeps the label and conditions the environment name.
- The paired machine sends ticket and PR-comment panes of its own focuses to a device, a built-in Perri focus's included. Closed in slice 2 (W9, difference 7).
- The chat PRD says "no tracker, pane, terminal or file content" for a satellite's focus (A1) and lists panes, file views and diffs on the phone as out of scope. This PRD replaces that line for the four allowed pane kinds and the terminal card, bounded by the trust table.
- Side-by-side regions on iPad at regular width. Kept.
- The PR queue pane's Approve swipe on the phone, legacy transport only. Removed.

---

## Operator decisions, 2026-12-08

All decided by the operator. Decisions 1 to 22: 2026-12-08. Decision 23, decision 25, and the part of decision 15 that says what a withheld pane reveals: 2026-12-11. Decision 24: 2026-12-18.

| # | Question | Decided | Why |
|---|---|---|---|
| 1 | Which pane kinds may leave Sendai and Kobe for his devices | Described-interface, text, file and diff panes, under the conversation's gate, redacted, memory-only on the phone, off with that Mac's transcripts switch. Ticket and PR-comment panes stay on the host and say so. An unknown or later kind stays | Ticket and PR-comment panes hold other people's words and data pulled from Jira and GitHub; the list is easy to widen later and awkward to narrow. The wider alternative was every kind the paired machine sends. Widening is a future decision, not a default |
| 2 | Panes a marked-but-shared focus wrote itself | They follow that focus's sharing decision. A pane holding content from a different, kept focus still stays. Where an agent author cannot be established, the pane stays | For a text pane or a described interface, withholding protects nothing the shared conversation does not already show, and makes the screen look broken. For file and diff panes the content-source rule and the size limits are the controls. The alternative was today's stricter rule (they stay on the Mac) |
| 3 | Focuses hosted on the paired machine | No sending there. The read-only parts (stalls and questions shown, S5) are built only when a primary of his hosts sessions | Sending there reverses a documented rule and has no person-only way to accept a device on a host with no Mac app; it would need a new trust decision |
| 4 | Terminal pane card | The terminal's label always; the environment name only from a Mac with "Also share sessions that have shown remote-shell output" on; the same on both paths | The label is his own name for the shell. For the paired machine, which sends both today, this narrows the environment name only. The alternative was the kind alone |
| 5 | `mother` and `perri` conversation reads on the paired machine | Refused (PR #695) | Built-ins are not sessions on the phone |
| 6 | Returning to Chat with a waiting card | The one-second tap guard restarts; the read stays as built | A tap aimed at something else must not land on Allow; the read gate is not this document's to change |
| 7 | Opening a focus from Sessions while a card this phone may answer is current | Opens on Chat, overriding the last tab | A 15-minute clock is running |
| 8 | Leaving the focus screen during Face ID | Nothing is signed | He is no longer looking at what he approved |
| 9 | The app-switcher snapshot of Chat and panes | Covered | Conversation and file text should not sit in a system snapshot |
| 10 | How chat and panes share the phone's column | A tab strip, Chat first | Built, costs nothing without panes, shows the agent's own titles. The alternative was a Chat / Panes segmented control |
| 11 | Where the message box lives | On Chat only | On a phone the keyboard would cover most of a pane. The alternative was under every tab |
| 12 | iPad at regular width | Today's side-by-side regions are kept | Built, and the one place he can read a pane and type at once. The alternative was the single strip at every width |
| 13 | Tab names | "Chat" first; "PR comments", "Interface" and "Pane" as defaults; never "View" or "Repl" | "View" is the tier's name; "Repl" is jargon |
| 14 | The legacy transport's controls | Removed with the pane screen | The only message box is the signed one. The alternative kept two focus screens in the app |
| 15 | A pane that stays on its Mac | An inert tab named "Pane" in the pane's place, with "This pane stays on <host>." Its count and position are visible and nothing else is: no title, kind, size or author, no dot, no caption, no stale time, and nothing when it changes (criteria 33, 33a, 33b). It is not hidden entirely. Confirmed 2026-12-11 | He needs to know the Mac has more, and a count and a position carry no content. The alternative was no tab |
| 16 | An agent shows a pane while he types or a card is current | He is never moved; the tab is dotted | An agent must not be able to move him off a card or a draft |
| 17 | Pane content on the phone's storage | None; memory only | Less at rest on the phone. The alternative was caching under the conversation's rule |
| 18 | The PR line | Shown only when there is a PR | A permanent line that usually says nothing |
| 19 | Slice order | S1, S2, then S4 and S3 as the push work lands; S5 per decision 3 | S1 settles the card's invariants before new content arrives beside the card |
| 20 | Panes the operator or the daemon put there | A pane whose recorded origin is the operator (a file or diff he opened himself in the Mac app) or the daemon (a built-in layout's default pane, the terminal card) follows the kind rule and the content-source rule. A pane of unknown origin stays. W1 records the origin on every pane and binding and marks today's unstamped ones unknown; they clear as they are re-bound or rewritten | Otherwise the file and diff panes decision 1 allows would be withheld whenever he opened them himself. The alternative was that such panes stay |
| 21 | How much of a pane a device is shown | On the pane's text after redaction: a file or diff pane up to 256 KiB; a text pane and each string of a described interface 16 KiB. On the frame as sent: a described interface 256 KiB in total; any one pane frame 1 MiB; one open of one focus 1 MiB of pane content, beyond that "Too large to show here. Open it on <host>." A cut pane ends "Shortened. The rest stays on <host>." Repaints: latest wins, at most one per pane per second, an unchanged repaint is not sent again | This is the one place a device is shown more than the chat would show of the same content (16 KiB, `src/ipc/chat_safe.rs:45`), chosen so a diff can be read to the end, and bounded so pane traffic cannot delay approval cards: one uplink from each Mac carries every device's traffic and its queue is counted in frames, not bytes (`src/ipc/uplink.rs:85`; a frame may be 4 MiB, `src/ipc/protocol.rs:53`). The alternative was 16 KiB for file and diff panes too |
| 22 | The paired machine's own focuses and the closed list of pane kinds | The closed list applies there too, built-ins' panes included (W9) | The same class of text leaves a Mac there today; this only narrows what is sent. The alternative was to leave it until a primary of his hosts sessions |
| 23 | When an approval card counts as on screen | Only while Chat is the frontmost tab (at regular width, inside the conversation region's visible frame) and the app is active; the rule fails closed (invariant 10; criteria 21 to 24a). Decided 2026-12-11 | Tabs are kept alive when hidden, which is how a hidden card could otherwise count as read |
| 24 | Copying replies and expanding tool rows on a focus the paired machine hosts | Only while the phone knows that machine serves redacted, capped reads (`device_read_safe_v1` announced and the phone connected to it). Otherwise a reply is shown but cannot be selected or copied, and a tool row stays a one-line summary. Focuses on other Macs are unaffected. Decided 2026-12-18 (after being put to the operator on its own) | A copy puts text on the clipboard, where it outlives the screen, and until the machine is known to redact, that text may hold a secret. This takes away something shipped in PR #677 for paired-machine focuses against an older daemon or while not connected. The alternative was to leave copying as shipped |
| 25 | The phone's default chat mode | Focus, the same as the Mac: tool-step detail starts folded and All activity is one choice away; the choice is kept per device. Decided 2026-12-11 | The operator asked for the Mac's reading mode on the phone and reads the Mac in Focus. It changes how the Chat tab looks on first launch after the update; the alternative was to start in All activity, today's look, and let the operator opt in |

## Outside this document (owners named; none is needed for slices 1 or 2)

- **The PR queue as a pane.** Owner: the operator, when he next widens the list of pane kinds. Decision 1 names four kinds that travel and two that stay and does not name the PR queue pane; under the closed list it stays on the host. Its rows already reach the phone through the Perri tab.
- **The app-switcher cover and the screenshot offer.** Owner: slice 1, as a device check. The offer captures the app's own window when he takes a screenshot inside the app; slice 1's cover over the app-switcher snapshot must not blank that capture. (Whose content a capture shows is settled above: the focus screen reports its host on every tab, criterion 8b.)
- **A decision notification opening its focus** (W6b). Owner: the push work on the daemon; no open PR plans it. Slice 3 ships without it: the tap opens the Queue tab.
