# Device activity log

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
