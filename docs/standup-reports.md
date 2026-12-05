# Stand-up reports

The Teri **Stand-up** tab shows the summary the operator reads at "Daily Stand Up: AI Referrals"
(10:00 am CT). The Teri skill generates it into `~/.claude/standup-reports/`; the daemon watches the
folder, treats every file in it as untrusted, validates and normalises each report, and sends the result
to the Mac app as `Sensitive` frames. This file is the contract: the generator reads it, and the fixtures in
[`tests/fixtures/standup/`](../tests/fixtures/standup/README.md) are its examples.

Source: `src/data/standup/` (`contract.rs` parser, `folder.rs` listing and safe reads, `central.rs` Central
time, `day_facts.rs` derived day states, `wire.rs` frames, `mod.rs` the watcher and service).

## Folder and names

- The folder is `$HOME/.claude/standup-reports/`. There is no environment or config override.
- Only regular files whose names match `^\d{4}-\d{2}-\d{2}\.(json|md)$` are considered.
- Ignored, never treated as malformed reports: dotfiles (the generator's claim file `.YYYY-MM-DD.claim`
  and temp files such as `.2026-12-02.json.tmp`), other names, subfolders, and symbolic links (never followed).
- If the folder itself is a symbolic link, it counts as **not set up**. Nothing outside the folder is read.
- The date in the name is the Central calendar date of the meeting. The `.md` is for humans: the daemon only
  notes that it exists (and its absolute path) and never parses it.
- **The file on disk is the truth.** A same-day file can be replaced at any time: the generator rewrites
  atomically, `--force` re-runs replace an `ok`, and a later `failed` never replaces an `ok` (the generator's
  rule, not checked here). The daemon simply re-reads.

## Writers

The Teri skill is the only writer: `ok`, `failed`, and `skipped`/`manual`. **Nostromo never writes to the
folder.**

## Shape, version 1

- `schema_version` (integer, required). `1` is rendered. A higher value gives the outcome `newer_version`
  ("Made by a newer generator; update Nostromo"), not rendered. Unknown fields are ignored at a known version.
- `report_date` (`YYYY-MM-DD`, required) must equal the file name's date.
- `status` (required): `ok`, `skipped` or `failed`.
- `reason`: null for `ok`; see "Reason sets". A missing or unknown reason never makes a file malformed.
- `reason_text`: optional, at most 200 characters.
- `generated_at` (required on every file): RFC 3339 with an explicit offset.
- `window {start, end, meeting?}`: required for `ok`, optional otherwise. Both times are RFC 3339 with an offset
  and `start` must be before `end`.
  - Windows are adjacent: `window.start` is the previous `ok` report's `window.end`, so a window can span a
    weekend or several skipped, missed or failed days. A multi-day window is normal, never a warning.
  - Lateness compares only `generated_at` with `window.end`: `generated_at >= window.end` means "generated
    after the meeting started".
- `warnings`: optional list of `{source, code}`; `source` is `calendar|jira|github|mother`, `code` is
  `unavailable|partial`. Unknown values are shown generically.
- `sections`: required for `ok` (may be empty), ignored on `skipped`/`failed`.
  - A section is `{key?, title, summary?, flags?, sections? | items?}`: subsections **or** items, never both.
  - At most 3 section levels and at most 80 sections in the file.
  - `key`: at most 100 characters, unique among siblings. `title`: 1-120 characters. `summary`: at most 200.
- Items:
  - `id` required, at most 64 characters, unique in the report. `headline` required, 1-280 characters.
  - `ticket` and up to 20 `related_tickets` must match `^[A-Z][A-Z0-9]{1,9}-[1-9][0-9]{0,6}$`. A key that does
    not match is **dropped** (no link, no error).
  - `status`: at most 40 characters.
  - Up to 20 `prs` entries `{repo: "owner/name", number}`. Each part of `repo` must match
    `[A-Za-z0-9_.-]{1,100}` and must not be `.` or `..`; `number` must be an integer from 1 to 99,999,999
    (0, a larger number, a negative, a fraction or a non-number is invalid). An invalid entry is **dropped**: the
    item and the report stay valid, exactly as for an invalid ticket key. More than 20 entries keeps the first
    20 *valid* ones (invalid entries do not count against the 20); the same holds for `related_tickets`.
  - `flags` (section or item) come from a closed set: `needs_ticket`, `changes_requested`, `multi_pr_series`,
    `security_sensitive`, `phi_sensitive_change`, `touches_my_ticket`. Unknown flags are ignored.
  - `details`: 0-60 nodes per item (all levels together; the 61st is `field_too_long`), at most 4 levels below
    the item (a fifth is `too_deep`). A node is a string or
    `{label?, text, children?}`. `text` at most 1,000 characters. `label` is one of
    `cause|fix|evidence|next|decision|question|note`; an unknown label renders as plain text (label dropped,
    text kept).
- Whole file: at most 512 KiB and at most 200 items, else the outcome is `too_large`. More than 80 sections is
  also `too_large`.
- Text is plain: control and bidirectional-override characters are removed (`untrusted::is_invisible`); line
  breaks in title, headline, summary and `reason_text` become spaces; detail text keeps `\n`; nothing is
  interpreted as markup or URL. Limits count the cleaned text, in Unicode code points (not bytes, not grapheme
  clusters). Nothing is truncated: an over-limit field is `field_too_long`.
- **Malformed** means any of: not valid JSON; a required field missing; a wrong type; a date mismatch; a
  duplicate item id; an unknown `status`; mixed `sections`+`items`; a fourth section level; `ok` without
  `window` or `sections`; `window.start >= window.end`; a string over its limit. A malformed day is never
  partially rendered.
- The file is UTF-8 JSON with a single object at the root. A byte order mark, invalid UTF-8 or anything else
  `serde_json` rejects is `invalid_json`; a root that is not an object is `wrong_type`.
- **The version is checked first.** `schema_version` must be a positive integer (`1`, or more for
  `newer_version`). It is checked before any other field, so a file with a higher version is `newer_version`
  whatever its shape (`f09-version-2` has no `report_date`, an unknown `status` and `sections` as an object).
  A missing `schema_version` is `missing_field`; `0`, a negative, a fraction (`1.0` too) or a non-number is
  `wrong_type`.
- Sibling sections must have distinct keys (after cleaning): a repeat is `duplicate_id`. A section with no `key`
  uses `t:<title>` as its key, so a sibling whose `key` is literally `t:<title>` collides with it, also
  `duplicate_id`. A `key` that is empty after cleaning (empty, only whitespace or invisible characters) counts as
  no key and falls back to `t:<title>`. Item `id`s are unique across the whole report, also `duplicate_id`.
- More than 20 `warnings` keeps the first 20.

## Reason sets

- `skipped` reasons in a file: `manual` only (written on the operator's explicit request). Any other value
  shows "Skipped" with no reason, valid and not malformed.
- `failed` reasons in a file: `calendar_unavailable`, `source_unavailable`, `timeout`, `budget_exceeded`,
  `phi_check_failed`, `internal`. An unknown reason shows "Failed".
- Derived day states (never in a file; computed by the daemon for **today** when no report file exists):
  `unknown`, `no_meeting`, `cancelled`, `declined`, `upcoming`, `missed`. See "Day facts".
- Malformed codes (closed, shown to the operator): `invalid_json`, `missing_field`, `wrong_type`,
  `date_mismatch`, `duplicate_id`, `unknown_status`, `mixed_section`, `too_deep`, `bad_window`,
  `field_too_long`, `unreadable`. Plus the separate outcomes `too_large` (bytes, items or sections) and
  `newer_version`.

## Day outcomes

`StandupOutcome` (one closed enum, per day in `days`): `ok`, `failed`, `skipped`, `malformed`, `too_large`,
`newer_version`, `markdown_only`.

## Day facts (a day without a report file)

`today_state` for a day with no `.json` is derived by `derive_today(facts, now)` from a `StandupDayFacts`
provider: `Unknown` gives `unknown`, `NoInstance` gives `no_meeting`, a cancelled instance `cancelled` (wins over
declined), `declined`, then `upcoming` while `now < start` and `missed` from `now >= start`. The source wakes at
the instance start to flip `upcoming` to `missed`. **A provider that cannot answer must return `Unknown`: never
guess.** This version ships only `UnknownDayFacts`.

## Fixtures and how to validate

`tests/fixtures/standup/` holds `reports/` (inputs), `expected.json` (verdicts), `wire/` (golden frames) and a
README mapping every fixture to the criterion it exercises. The generator validates by installing each report
under its `install_as` name and comparing the daemon's outcome.

## Wire

Frames (all `Sensitive`, topic `Work`, never sent to a network peer or the uplink):

- `ServerMsg::StandupState { state }` (`type: "standup_state"`), retained under key `standup`.
  `StandupState {folder, error_class?, today, today_state, days (newest first, at most 365), latest?, last_good?,
  jira_host?}`.
- `ClientMsg::StandupDayRequest { request_id, date }` (`type: "standup_day_request"`), `date` a `YYYY-MM-DD`
  string, answered by a targeted `ServerMsg::StandupDay { request_id, result }` (`type: "standup_day"`).
  `result` is the work-result envelope: `{status: "ok", value: StandupDay}` or `{status: "err", value:
  {code, message}}`. Codes: `unknown_item` (not a date, or no file for it, or a symbolic link or a folder that is
  not set up), `requires_secure_connection` (a network peer; **no file is read**), `not_available` (no source
  installed), `internal` (the reader task stopped). At most 4 requests read files at once; the rest wait.
- A section's `path` is its key path from the root: `key`, or `t:<title>` with no key, joined with `/`;
  `/` and `%` inside a segment are written `%2F` and `%25`, so two sections never share a path.
- Only the newest 365 days are opened and listed. Files dated after tomorrow (Central; a wrong clock in the
  generator) are ignored: they take no slot, are never listed, and are counted in one debug log fact (a
  count, no names). A report dated tomorrow is listed but is never `latest` or `last_good`, and neither is any
  report dated after today. A state build (listing, stats, reads of changed files) runs on a blocking thread;
  a file that could not be read is tried again on every build, never cached. A file event starts a 250 ms debounce (2 s at most) and nothing is read until it
  ends; a 5-minute rescan catches anything an event missed.
- Link rules: the daemon builds the only links. A Jira link is `https://<jira host>/browse/<KEY>`; a PR link is
  `https://github.com/<repo>/pull/<number>`. No URL appearing in report text is ever turned into a link field.
- Times are formatted in `America/Chicago` by the daemon (DST-correct, independent of the process `TZ`):
  `Fri 3-12 10:00 am CT`. When a window's ends fall in different years the year is added to both
  (`Tue 12-29-2026 10:00 am CT → Mon 1-4-2027 10:00 am CT`).
- Welcome feature: `standup_reports_v1`. An older Mac ignores the new frame types.

### Frame fields

Every optional field is **left out when absent, never `null`**. Types are JSON: `string`, `int`, `bool`, lists
and objects. Fields marked `?` are optional.

- `StandupState`: `folder` (`loading|ready|not_set_up|error`), `error_class?` (`io|internal`), `today` (the
  Central date, string), `today_state` (`TodayState`), `days` (`[DaySummary]`, newest first, at most 365; always
  present), `latest?` (`StandupDay`), `last_good?` (date string), `jira_host?` (the bare host).
- `TodayState`: `kind` (`ok|failed|skipped|unreadable|none`), `count?` (int; only for `ok`), `derived?`
  (`unknown|no_meeting|cancelled|declined|upcoming|missed`; only when `kind` is `none`), `meeting_start_line?`
  (`10:00 am CT`; only for `upcoming` and `missed`).
- `DaySummary`: `date`, `outcome` (`ok|failed|skipped|malformed|too_large|newer_version|markdown_only`),
  `item_count?` (int; only for `ok`), `has_json` (bool), `has_md` (bool).
- `StandupDay`: `date`, `outcome`, `malformed_code?` (the closed list above; only for `malformed`), `has_md`
  (bool), `md_path?` (absolute path; only when the `.md` exists), `digest` (hex SHA-256 of the file's bytes;
  empty for `markdown_only` and `unreadable`), `report?` (`Report`; only for `ok`, `skipped` and `failed`).
- `Report`: `status` (`ok|skipped|failed`), `reason?` (a known reason only), `reason_text?`, `generated_line`,
  `late` (bool), `window_line?`, `date_line`, `warnings` (`[Warning]`; always present, may be empty),
  `sections?` (`[Section]`; **left out when empty**, always empty for `skipped` and `failed`).
- `Warning`: `source` (`calendar|jira|github|mother|unknown`), `code` (`unavailable|partial|unknown`), `text` (a
  fixed sentence per pair).
- `Section`: `path`, `level` (int, 1-3), `title`, `summary?`, `flags` (`[string]`, may be empty), `count` (int,
  every item below), `sections` (`[Section]`, may be empty), `items` (`[Item]`, may be empty). Sections with no
  items below them and no summary are pruned.
- `Item`: `id`, `headline`, `flags` (`[string]`), `ticket?`, `ticket_url?` (only with a ticket and a Jira host),
  `status?`, `ticket_line?` (`RM-1221 · Done`, or the PR labels joined with `, ` when there is no ticket),
  `related` (`[RelatedTicket]`), `prs` (`[PullRequest]`), `details` (`[Node]`); the three lists are always
  present.
- `RelatedTicket`: `key`, `url?` (only with a Jira host).
- `PullRequest`: `repo` (`owner/name`), `number` (int, 1 to 99,999,999), `label` (`<name>#<number>`), `url`.
- `Node`: `label?` (`cause|fix|evidence|next|decision|question|note`), `text`, `children` (`[Node]`, always
  present).

## Send to agent

The Mac's existing Send to agent sheet can send one report item. It reuses `work_send_preview_request` and
`work_send` with the item id `standup:<YYYY-MM-DD>:<item id>` (the item id percent-escaped as other work ids are,
see `standup::send::item_id`). No new frame exists.

- The client sends only that id and the operator's own instruction. The item's text is **rebuilt by the daemon**
  from the file on disk at preview and again at send (`standup_service().day(date)`, all of the reader's bounds):
  the day must be `ok` and still contain the item, else `unknown_item` (malformed id, no such date or item,
  `malformed`/`too_large`/`skipped` day, a symlinked file, no service).
- The id the daemon uses everywhere after the lookup (duplicate check, sent ledger, preview `item_id`, the Mother
  brief) is rebuilt from the item found on disk, so two spellings of one item's id are one item.
- The text is `standup::item_plain_text`: the headline with each flag's display name in brackets (table below),
  `ticket_line`, `Related: ` tickets and (when a ticket took the line above) `PRs: ` labels, then the details as
  `- ` bullets with two spaces per level and labels as `Cause: `. A detail's line breaks are kept: every
  continuation line (a blank one too) is indented to the bullet's text column, i.e. two spaces per level plus
  two for the `- `. The checked-in files in `tests/fixtures/standup/copy/` are the format; the Mac copies the same. The preview shows it read-only and unfenced; `create_focus` seeds the agent with
  it inside the untrusted-data fence, the operator's instruction outside it.
- Defaults: agent `claudia`, no suggested directory, label = the ticket key, else the headline cut to 32 characters.
  Destinations, the duplicate rule and the work-derived focus registration are those of every other item.
- Welcome feature `standup_send_v1`: advertised only when the stand-up source and the work send path are both
  installed. The Mac shows "Send to agent…" on report items only when it is present; an older daemon would answer
  `unknown_item`.
- Both requests are refused for network peers (`requires_secure_connection`) before any file is read.

### Flag display names

One table, `standup::contract::FLAG_DISPLAY_NAMES`; copied text (item, section, report) and the tab's tags use
these names. A flag code outside the closed set is dropped by the parser and so never copied.

| Code | Display name |
| --- | --- |
| `needs_ticket` | Needs a ticket |
| `changes_requested` | Changes requested |
| `multi_pr_series` | Series |
| `security_sensitive` | Security |
| `phi_sensitive_change` | PHI-sensitive change |
| `touches_my_ticket` | Your ticket |

## Audience rule

Report content is third-party text about the operator's work. `StandupState` and `StandupDay` are classified
`Sensitive`: the operator's local app receives them (live, from the replay ring and in the attach snapshot);
TCP and paired-device peers do not; the uplink forwarder and the primary's satellite ingest drop them.
`tests/standup_audience.rs` checks every path.

## What is logged

Only the date, the outcome, the malformed code, a byte size and an error class. Never a headline, a title, a
summary, an id, a detail, a ticket, a PR or a `reason_text`.
