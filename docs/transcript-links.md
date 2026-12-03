# Links in the conversation (Mac)

Run Command, slice 3. In the Mac transcript, `https:`, `http:` and `mailto:` links in an agent's prose and
in the operator's own messages are clickable. Policy is `UI/Views/TranscriptLinkPolicy.swift`
(Foundation-only, so the host-less test bundle covers it); the click path is `TranscriptLinkHandler`; the
confirmation sheet is `LinkMismatchSheet`; the card's text view is `MarkdownCardTextView`.

Link text is untrusted: an agent quoting a hostile page can put anything in it. The rules below are what
keep one click from going somewhere the operator did not mean, and keep the text itself from hanging the app.

## What is a link

- Bare `https://…` / `http://…` URLs, bare email addresses (opened as `mailto:`), and Markdown
  `[text](url)` (shown as its text, agent prose only; the operator's messages get no Markdown).
- Trailing `.`, `,`, `;`, `:`, `!`, `?`, quotes, `*`, `_` and a closing bracket without an opener are not part of
  a bare URL (a balanced `(…)` stays).
- Prose with a link renders in the Markdown card (`TextBlockView.hasMarkdown`), the one prose view whose text
  can carry links. Pipe tables do not link.
- **Every other scheme is text** (`file:`, `javascript:`, `ssh:`, `vscode:`, `data:`, app schemes, relative
  links): no `.link` attribute, nothing opens. A Markdown link with such a target stays literal Markdown.
- **Code never links:** fenced blocks, inline code spans, and Markdown written inside inline code.
- **Never linked, bare** (it stays plain text): an `http(s)` URL with a user name or password in front of its host
  (`https://github.com@evil.example/`, and the backslash form `https://github.com\@evil.example/`); a URL
  longer than 2,048 characters after its scheme; a target with a space, a control character, a bidi control or
  any other invisible format character (zero-width, joiners, soft hyphen, U+061C).
- **Bounds** (the text is untrusted, so the work is bounded; each is a constant in `TranscriptLinkPolicy`):
  - detection is one forward pass over the text to find where each whitespace-free run starts and whether it
    holds a `://` (so "is this address inside a URL" is a lookup, never a walk back), then two regular
    expressions over the text between the runs examined. Cached per text;
  - a whitespace-free run longer than 16,384 characters (`maxRunLength`) is not examined at all and holds no link;
  - at most 1,000 URL candidates and 1,000 email candidates are examined per text (`maxCandidatesPerText`),
    **rejected ones included**, so a text full of near-misses is bounded whatever it holds;
  - at most 200 links per text block (`maxLinksPerText`): the first 200 in the order of the text, whatever their kind;
  - a Markdown link is found from each `](` by looking back at most 512 characters (one pass: the look-back stops
    at the previous `]`), and a `](` whose `)` is not within 2,064 characters, or has a line break before it, is
    skipped without running the expression: the next `)` and line break are each looked for once;
  - a bare URL is at most 2,048 characters after its scheme; a Markdown label is at most 512 characters and its
    target at most 2,064; a link text over 1,024 characters is not a label and always asks (below).
- **Streaming.** A reply's text changes on every chunk. A text that extends one scanned before is scanned from
  the start of that text's last whitespace-free run (everything before it can no longer change), and the result
  is the same as a scan of the whole text (a test checks it chunk by chunk, against hostile and ordinary texts).
  A last run already over the limit is skipped to its end, so a hostile wall of characters costs one look at
  each new character, not a rescan. Up to eight texts are remembered (several replies can stream at once); a
  text shorter than 256 characters is just scanned again.
- **`mailto:`** only opens a draft. Only the `subject`, `cc`, `bcc` and `body` fields are kept; any other
  query field is dropped, and an invalid address makes the whole link text.
- The operator's own messages link bare URLs and addresses, with no hover label (the text is the address).
  Only a message the operator typed: a turn with no `origin` (see "Whose words" below).

## Click

A plain click opens the link (`NSWorkspace.shared.open`); ⌘+click does the same. Return opens the link in
keyboard focus (Tab and Shift-Tab step through a card's links; the selection marks the one in focus). The
right-click menu on a link has one **Open Link** (first), which goes through the same gate as a click as a
menu pick, and **Copy Link**, which copies the real target. A force click or three-finger tap on a link, and
Look Up on one, do nothing: they would preview (load) the page with no gate and no sheet. Automatic link and
data detection are off in the card; links come only from this policy.

Link clicks are claimed in one place, `MarkdownCardView.textView(_:clickedOnLink:at:)`. A future ⌘+click on a run
icon is another view's and must not pass through it.

## Person-only

Every open, and the sheet's Open, goes through `HumanGesture.permit`: a click or key from app-control, a stale
event, or an Accessibility press with VoiceOver off opens nothing. The QA instance that allows synthetic input
(`SyntheticInputGate.allowsSynthetic`) is the one exception. A context-menu pick is accepted the way other
context-menu actions are (`menuSelection` and `contextMenuPick`); every other check stands.

## Hover

The card shows the real target under the pointer. The scheme and the **whole host are always shown**: the label
wraps (by character) instead of truncating, so a host wider than the card shows in full; only the part after
the host (path, query, fragment) is cut, at 80 characters with `…`. The host is bold. A non-ASCII host is
followed by its `xn--` form (`bücher.example (xn--bcher-kva.example)`); a host that mixes scripts in one label
(Latin with Cyrillic or Greek, say) is shown in its `xn--` form alone. Bidi controls and other invisible
characters are shown as `�`.

## When the operator is asked first

A sheet, "The link text says … / but opens / <address>" with the host in full under it, Cancel (default; Return
and Escape) and Open, appears instead of opening, when:

- **The text names a different place.** The link's text (and the text read around it: the link plus the
  non-space characters touching it) is, or contains, a URL, a bare host (`github.com`, `www.…`, any `name.tld`
  that is not a file name such as `README.md`) or an email address that differs from the target's. The text is
  read **word by word**, split on white space and `, ; ( ) [ ] { } < > " |` and the quote marks (a word joined to the next by a colon that is
  not a scheme's, `see:github.com`, is also read as the two words), with `. , ; : ! ?`
  trimmed from each word; if ANY word names a different host, the sheet shows: `[Sign in at github.com](https://evil.example/)`
  asks, `[github.com and evil.example](https://github.com/)` asks, `[Sign in at github.com](https://github.com/)` does not.
  The text is first normalised: zero-width and other format characters removed, NFKC (fullwidth letters and
  dots, the one-dot leader, `…`), and U+3002 and U+FF61 read as `.`, so `github．com`, `github。com` and
  `github․com` are `github.com`. Text that reorders itself (a bidi override, embedding or isolate) always asks.
- **What counts as the same host.** Equal after: lower case; NFKC; IDN to `xn--` form; trailing dots removed; a
  single leading `www.` removed from both. Nothing else: not a suffix, a prefix or a substring. So
  `github.com` matches `GitHub.COM`, `github.com.` and `www.github.com`, and does **not** match
  `github.com.evil.example`, `evil.example/github.com`, `notgithub.com`, `docs.github.com`, `github.co` or
  `www.www.github.com`. A port or path in the text is not compared.
- **The target has a user name or password** (`[click](https://github.com@evil.example/)`), whatever the text
  says; the sheet calls out the real host (`evil.example`). Text that itself writes a URL with a name in front of
  its host (`[https://github.com@evil.example/](https://evil.example/)`) asks too.
- **A `mailto:` target reaches anyone but the one address shown**: `[ops@example.com](mailto:ops@example.com,evil@x.com)`
  and a `cc` or `bcc` field ask; `subject` and `body` do not.
- **The target is `localhost` or an IP address in any spelling** (`127.0.0.1`, `2130706433`, `0x7f.1`, `[::1]`),
  bare or Markdown.

Every string on the sheet and on the hover label goes through `displayText`: bidi controls, other invisible format
characters, control characters (including U+000B, U+000C and U+0085) and the line and paragraph separators
(U+2028, U+2029) become `�`, so link text cannot fake a line of its own such as "but opens …". The link's text, and
the text read around it, are cut with `…` at 200 characters; the address and the host line are never cut. The text read
around a link is read at most 1,025 characters each way, which is already "not a label".

Hosts that resolve to loopback only through DNS (a wildcard-DNS service such as `127.0.0.1.nip.io`) do not raise the
local-address sheet: only `localhost`, a `.localhost` name and an IP literal in any spelling do. The app does no
lookup before it opens a link.

File-extension look-alikes are a documented trade-off: `[docs.rs](…)` and `[x.py](…)` are file names to the guard
(the endings in `TranscriptLinkPolicy.fileExtensions` are not taken as top-level domains), so they do not ask.

## Whose words

Links in a user bubble are live only when `turn.origin == nil`: the daemon's mark that the turn is not one it
recognises as injected. A turn the daemon wrote for a followed terminal (`origin` is a terminal delivery or
follow notice) can hold text a followed program printed, so its "also sent" bubble is plain text. The daemon
tags the kinds it recognises (peer messages, skills, summaries, Mother notices, task wakes, terminal
deliveries, `src/ipc/stream_json.rs`, `has_injected_signal` and `other_injected_origin`) and those draw as a
muted marker, not a bubble.

**Known limit:** a user-role message the daemon does not recognise as injected is treated as the operator's. A
CLI-written message of some other shape (hook output, system-reminder text, a slash-command expansion, a kind
added later) that carries no provenance field has no `origin`, is drawn as the operator's bubble, and its bare
URLs and addresses are linked. The Mac app has no positive "the operator typed this" signal to link on instead:
the daemon knows one (`line_is_human`, `line_is_host_sent`: `promptSource` of `typed`, `queued` or `sdk`) but does not
put it on the wire turn, and the Mac side has only the optimistic echo of its own composer (gone on every reattach
and replay) and `sentFrom` (a paired device only). Carrying that signal on the turn is a daemon and wire change,
not part of this slice. What a link in such a bubble can do is still bounded by everything above: only
`https:`, `http:` and `mailto:` open, bare URLs with a user name never link, a click needs a person, and a local or
numeric address asks first.

## Untrusted output

Tool calls, tool results and other tool output never carry links; they keep copy. Document panes are unchanged
(`DocumentLinkPolicy`: https only, plus their action scheme).
