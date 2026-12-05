# Device activity log

Which sessions a device may see at all is in [device-sharing.md](device-sharing.md).

A Mac that is the satellite of an Act device (and the primary, for what it refused) keeps
`~/.nostromo/device-activity.jsonl` (mode 0600; `NOSTROMO_DEVICE_ACTIVITY_PATH` overrides it): one JSON line per
device action and per refusal, never message text. Lines are kept 35 days (the promise is 30); the file is capped
at 64 MiB.

* **A flood cannot wipe it.** Refusals are written five per device per 10-minute window (15 across all devices)
  and status reads one per device per window (3 across all); the rest are counted, and the count is written as one
  `suppressed: K` line when the window ends (at the next device frame after it). A device id the log has not seen is
  tracked until 256 are, then they share one counter.
* **Fields are bounded where a line is made.** Control characters are stripped; a device id or device name over
  128 characters, a tag over 256 or an action id over 64 is logged as `<oversized>`, never as its content. A frame
  with an oversized device id or tag is refused `malformed`. No line over 4 KiB is written.
* **At the cap, actions last.** The oldest refusal and status lines go first; the lines about actions that
  ran (sent, stopped, taken back, lost, dropped by a Stop, ended with the session) go only if that is not enough.
* **`lost` carries `reason: may_have_reached`.** The daemon stopped after the action was recorded and before it
  said how it ended: the text may have gone in.

## Answer wire format (slice 4's signer must match)

A `device_act_answer` is signed over the usual canonical bytes with this body (hashed with SHA-256, base64url):
`"{tool_use_id or ''}\n{turn_id}\n{block_index}\n{option_index}\n{option_label}"`. Because the body is split on
`\n`, `tool_use_id` and `turn_id` may hold **no control character at all** (`\n`, `\r`, tab, NUL, ESC, DEL, U+0085 ...;
the Rust `char::is_control`): the primary and the satellite both refuse such an answer `malformed` before the
signature is looked at, so a body can be split only one way. `tool_use_id` (when present) and `turn_id` are 1-128 bytes;
the label is 1-200 characters with no NUL (it is the last field, so it may hold anything else).

## Upgrade order for the Act questions slice is REQUIRED

Upgrade the **primary (Tokyo) first**, then the satellites (Sendai, Kobe). A satellite upgraded first publishes
`session_question_state`, `session_approval_stall` and `session_device_gate` attach frames that an older primary does
not know; each is counted as junk against that uplink's publish allowance (burst 200, then the primary closes the
connection, `ws.rs`). There is no cheap guard (the satellite would have to hold those frames back until the primary's
`Welcome` advertises a feature, which means a new feature string, a handshake field and Welcome goldens), so the order
is the rule. `QuestionState` and `StallState` now decode an unknown value as `Unknown`, so later additions do not break
an older primary the same way.
