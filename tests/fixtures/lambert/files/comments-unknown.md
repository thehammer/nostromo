---
# Lambert node file. Edited by hand and by tools.
node_id: apple-watch.watch-settings-sync   # never renamed
title: Sync watch settings
grain: task
status: ready   # advanced by Mother
parent_id: apple-watch
after: [apple-watch.pairing]
reviewer_notes: keep an eye on the keychain access group
# approach is filled in by the framer
approach:
  summary: Settings sync rides the paired channel.   # one line
  touches:
    - src/devices/settings.rs
  committed_at: 2026-12-21
done_when: Changing a setting on the phone shows on the watch within 5 s.
created: 2026-12-21
updated: 2026-12-21   # bumped by the tools
# end of front matter comment
---
# Sync watch settings

Body text, with a horizontal rule below.

---

Trailing prose that must never be touched.
