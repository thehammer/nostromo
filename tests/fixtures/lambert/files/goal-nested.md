---
node_id: apple-watch.pairing
title: Pairing
grain: goal
status: in-progress
parent_id: apple-watch
after: []
approach:
  summary: Pair through the phone; the watch never reaches the daemon.
  commits_to:
    - The watch never talks to the daemon directly during pairing.
  touches:
    - src/devices/pairing.rs
  interfaces:
    changes:
      - DevicePairingRequest
    uses:
      - DeviceChannel
  constraints_read:
    - apple-watch
  committed_at: 2026-12-21T09:30:00-06:00
  pick_reason:
    - question: Which transport carries the pairing code?
      chose: the existing device channel
      rejected:
        - a new Bluetooth side channel
      reason: no new transport to secure
      at: 2026-12-21T09:30:00-06:00
conflicts_with:
  - apple-watch.watch-settings-sync
  - apple-watch.watch-complications
resolution:
  - with: apple-watch.watch-settings-sync
    kind: reorder
    conflict: file
    detail: settings sync runs after pairing; both edit pairing.rs
    at: 2026-12-21
    first: apple-watch.pairing
  - with: apple-watch.watch-complications
    kind: accept
    conflict: semantic
    detail: both mention pairing copy; the wording differs but does not collide
    at: 2026-12-21
    reason: the operator accepted the overlap
framer_mode: pick_and_record
lineage:
  session_id: frmr-20261221-apple-watch-a3f2
  event_index: 47
  epoch: 1
mother_jobs: []
prs: []
created: 2026-12-21
updated: 2026-12-21
---
# Pairing

A goal with children.
