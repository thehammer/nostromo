---
node_id: demo.task-a
title: Task A
grain: task
status: ready
parent_id: demo
approach:
  summary: Do the A work in one pass.
  commits_to: [one pass]
  touches: [src/a.rs]
  interfaces:
    changes: []
    uses: []
  constraints_read: [demo]
  committed_at: 2026-12-05
done_when: The A work is done.
created: 2026-12-03
updated: 2026-12-05
---
# Task A
