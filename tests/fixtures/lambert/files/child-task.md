---
node_id: apple-watch.pair-through-phone
title: Pair the watch through the phone
grain: task
status: ready
parent_id: apple-watch
after: [apple-watch.watch-signing-key]
blocked_on: []
approach:
  summary: Phone relays the pairing code over the existing device channel; no new transport.
  commits_to:
    - The watch never talks to the daemon directly during pairing.
  touches:
    - src/devices/pairing.rs
    - src/devices/pairing_tests.rs
  interfaces:
    changes: [DevicePairingRequest]
    uses: [DeviceChannel]
  constraints_read: [apple-watch.watch-signing-key, apple-watch]
  committed_at: 2026-12-21
done_when: A watch shows "Paired" within 10 s of the operator approving it on the phone.
created: 2026-12-21
updated: 2026-12-21
---
# Pair the watch through the phone

Implementation notes live here and are never touched by the tools.
