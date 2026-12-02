# Links in the conversation (Mac)

Run Command, slice 3. In the Mac transcript, `https:`, `http:` and `mailto:` links in an agent's prose and
in the operator's own messages are clickable. Policy is `UI/Views/TranscriptLinkPolicy.swift`
(Foundation-only, so the host-less test bundle covers it); the click path is `TranscriptLinkHandler`; the
deceptive-text sheet is `LinkMismatchSheet`.

- **What is a link.** Bare `https://…` / `http://…` URLs, bare email addresses (opened as `mailto:`), and
  Markdown `[text](url)` (shown as its text, agent prose only; the operator's messages get no Markdown).
  Trailing `.`, `,`, `;`, `:`, `!`, `?` and a closing bracket without an opener are not part of a bare URL.
  Prose with a link renders in the Markdown card (`TextBlockView.hasMarkdown`), the one prose view whose text
  can carry links. Pipe tables do not link.
- **Every other scheme is text** (`file:`, `javascript:`, `ssh:`, `vscode:`, `data:`, app schemes, relative
  links): no `.link` attribute, nothing opens. A Markdown link with such a target stays literal Markdown.
  Code never links: fenced blocks, inline code spans, and Markdown written inside inline code.
- **`mailto:`** only opens a draft. Only the `subject`, `cc`, `bcc` and `body` fields are kept; any other
  query field is dropped, and an invalid address makes the whole link text.
- **Click.** A plain click opens the link (`NSWorkspace.shared.open`); ⌘+click does the same. Return opens the
  link in keyboard focus (Tab and Shift-Tab step through a card's links; the selection marks the one in focus).
- **Hover.** The card shows the real target under the pointer with the host in bold; a host that mixes scripts
  in one label (Latin with Cyrillic or Greek, say) is shown in its `xn--` form.
- **Deceptive text.** When a Markdown link's visible text is, or contains, a URL, a bare host (`github.com`,
  `www.…`, any `name.tld` that is not a file name such as `README.md`) or an email address that names a
  different host (case-insensitive, IDN-normalised, leading `www.` ignored) or address than the target, a
  click opens a sheet instead: "The link text says … but opens …", Cancel (default; Return and Escape) and
  Open. The text read is the link plus the non-space characters touching it, with zero-width and bidi
  characters and wrapping punctuation removed.
- **Person-only.** Every open, and the sheet's Open, goes through `HumanGesture.permit`: a click or key from
  app-control, a stale event, or an Accessibility press with VoiceOver off opens nothing. The QA instance
  that allows synthetic input (`SyntheticInputGate.allowsSynthetic`) is the one exception.
- **Untrusted output.** Tool calls, tool results and other tool output never carry links; they keep copy.
- The operator's messages link bare URLs and addresses, with no hover label (the text is the address).
- Document panes are unchanged (`DocumentLinkPolicy`: https only, plus their action scheme).
