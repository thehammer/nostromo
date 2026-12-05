# Stand-up report fixtures

Shared between the Nostromo daemon tests (`tests/standup_*.rs`) and the Teri stand-up generator.
Every file contains **synthetic** content only: ticket ids and made-up headlines, no real person,
patient, facility or organisation. Never copy anything from `~/.claude/standup-reports/` here.

- `reports/` the input JSON files.
- `expected.json` the verdict for each file: `{file, install_as, outcome, malformed_code?, item_count?, notes}`.
  `install_as` is the `YYYY-MM-DD.json` name to copy the file to. `outcome` is one of `ok`, `skipped`,
  `failed`, `malformed`, `too_large`, `newer_version`.
- `wire/` the daemon's golden frames (`standup_state` / `standup_day`), written by the real serialisation
  path at the pinned clock `2026-12-02T15:50:00Z` (9:50 am CT) by `tests/standup_wire_golden.rs`.
  Rewrite them with `UPDATE_GOLDEN=1 cargo test --test standup_wire_golden` (in the RWX sandbox)
  and review the diff: the Mac decodes the same files, so they are never edited by hand.

Built at run time, not committed: `f10-too-big` (just over 512 KiB) and the `f14-*` folder cases
(a `.md`-only day, a symlinked `.json`, `.2026-12-02.json.tmp`, `.2026-12-02.claim`, `notes.json`, a subfolder
named `2026-12-05.json`).

## How the generator validates

For each entry in `expected.json`, a generator-side check should write the file's bytes to
`install_as` in an empty folder and compare the daemon's verdict. The Teri generator's own output must
land on `ok` with the item count it reports; for the `malformed` / `too_large` / `newer_version` files it
should fail its pre-write check for the same reason. The rules are in `docs/standup-reports.md`.

## Which criterion each fixture exercises

| Fixture | PRD criterion / plan id |
|---|---|
| `f01-teri-structure` | 2, 4, 6, 7, 9, 19 (SD-2, SD-4, SD-5, SD-10); three levels, Reviews summary, `needs_ticket`, 280-char headline, 4-deep details with every label, `CORE-` ticket with related tickets |
| `f01b-themes` | 3, 5 (SD-3); theme subsections at depth 3, section-level `needs_ticket` |
| `f02-carefeed-only` | 3 (SD-3); no Ops and no Personal |
| `f03-minimum-items` | 7, 9 (SD-5); id + headline only |
| `f04-empty-and-summary-only` | 3, 5 (SD-3); empty section hidden, summary-only section shown |
| `f05-skipped-*` | 13, 14 (SD-8) |
| `f06-failed-*` | 13, 14 (SD-8) |
| `f07-warnings` | 10 (warnings, unknown source shown generically) |
| `f08-*` | 16, 17, 18 (SD-9); at least one per malformed code the parser can produce (a test enforces it; `unreadable` is a read failure, not a file) |
| `f09-version-2`, `f09-version-2-valid`, `f09-v1-unknowns` | 16 (SD-9); newer version whatever the shape (`f09-version-2` is invalid under version 1: the version is checked first); unknowns ignored |
| `f10-*` | 18 (SD-9); item and section bounds; `f10-at-limits` is the frame-size check |
| `f11-*-dst` | 10, 11, 12 (SD-6); Central time across a DST change |
| `f12-invalid-structured` | 19 (SD-10); invalid values dropped, no link |
| `f12b-pr-number-bound` | 19 (SD-10); a PR number above 99,999,999 (or 0) is dropped, the item stays |
| `f13-plain-text` | 20 (SD-11); markup carried as typed, control and bidi characters removed |
| `f15-*` | 10 (SD-7); late and exactly-at-end |
| `f16-empty-sections` | `ok` with no sections |
| `f17-weekend-window`, `f18-skipped-days-window` | 10 (SD-6, SD-7); multi-day windows are normal |
| `f19-replace-a/b` | 22 (SD-13); live replace |
| `f20-log-marker*` | 26 (SD-18); nothing from a report reaches a log |
