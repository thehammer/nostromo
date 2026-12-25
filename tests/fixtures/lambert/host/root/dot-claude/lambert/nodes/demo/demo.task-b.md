---
node_id: demo.task-b
title: Task B
grain: task
status: ready
parent_id: demo
approach:
  summary: Do the B work in one pass.
  commits_to: [one pass]
  touches: [src/b.rs]
  interfaces:
    changes: []
    uses: []
  constraints_read: [demo]
  committed_at: 2026-12-05
done_when: The B work is done.
created: 2026-12-03
updated: 2026-12-05
---
# Task B
