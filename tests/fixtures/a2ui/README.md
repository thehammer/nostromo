# A2UI golden frames

Whole `ServerMsg::PaneContent` frames for a kept `json_snapshot`, exactly as
the daemon serialises them: the agent's `value` plus the described interface
(`content.interface`, three A2UI v1.0 messages) the daemon built from it.
Every frame is for focus `notes-1`, pane `notes`, authored by an ordinary
(not local-only) session in `notes-1`. Each message's `surfaceId` is
`pane-` and the lowercase hex SHA-256 of `notes-1\nnotes`: unique per focus and
pane, stable across pushes and restarts.

**Never edit these files by hand.**

- **Written by** `tests/a2ui_json_snapshot_golden.rs`, which builds each frame
  with the real builder (`nostromo::a2ui::build_json_snapshot_interface`).
  After an intended change to the builder or the wire shape, regenerate them in
  the RWX sandbox and review the diff:

  ```
  rwx sandbox exec -- env CARGO_PROFILE_DEV_DEBUG=0 UPDATE_GOLDEN=1 \
    cargo test --test a2ui_json_snapshot_golden
  ```

  Without `UPDATE_GOLDEN=1` the test compares the daemon's output with the
  committed file and fails on any drift.

- **Read by** the NostromoKit renderer test (draws each interface), and the
  Mac and iOS decode tests (decode each frame as a `pane_content` message).

| File | What it pins |
| --- | --- |
| `json_snapshot_object.json` | an object's keys as rows in byte order; each value's text form |
| `json_snapshot_array.json` | an array's items as rows keyed `0`, `1`, ... |
| `json_snapshot_scalar.json` | a scalar as one row keyed `value` |
| `json_snapshot_null.json` | `null` as one row keyed `value` |
| `json_snapshot_empty.json` | an empty object: no rows |
| `json_snapshot_nested.json` | nested arrays and objects written inline, deterministically |
| `json_snapshot_markdown.json` | markdown, links, images and HTML in values stay data, byte for byte |
| `json_snapshot_unicode.json` | non-ASCII keys and values, emoji, right-to-left text (with bidi controls and a combining mark, deliberately) |
| `json_snapshot_numbers.json` | integers, floats (`1.0`, `1e+21`) and booleans as serde_json prints them |
| `json_snapshot_forty_rows.json` | 40 rows (`k00`..`k39`), interface version 1 |
| `json_snapshot_forty_rows_one_changed.json` | the same with only `k17` changed, interface version 2 |
| `client-described-interface-drawn.json` | the client-to-daemon `described_interface_drawn` frame (a renderer's report that it drew interface `version` of a pane; the Mac and iOS encode against it). Written by `tests/described_interface_drawn.rs` with `UPDATE_GOLDEN=1` |
