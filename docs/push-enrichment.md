# Push notifications: operator guide to on-phone enrichment (W16)

A push notification carries a fixed-vocabulary sentence (`Job 3f9a1c2e asked a
question`) and nothing the operator or a repository wrote. **Enrichment** is the one exception: when a
notification arrives on your phone and the phone can reach your Mac (the WireGuard on-demand tunnel is
up), the phone's Notification Service Extension asks the primary, over the phone's own authenticated
socket, for the item's **first line** (a Mother job's question, a PR's title, a decision's prompt, at most
140 characters) and shows it as the notification body. The line never passes through Apple.
If the phone cannot reach the primary within about four seconds, the notification shows the fixed
sentence, unchanged.

This page is the operator's reference for turning enrichment on and off and for what it can still expose.
Setting up sending (your APNs key) is in [`docs/push.md`](push.md); the product
contract is [`docs/prds/push-relay.md`](prds/push-relay.md) ("On-phone enrichment") and the plan is
[`docs/plans/backplane/W16-ios-push-enrichment.md`](plans/backplane/W16-ios-push-enrichment.md).

## What turns enrichment on

Enrichment is **default-deny**. The primary returns text for an item only if **all** of these hold:

1. **The item's host is classified `personal`** under `[push.hosts]`. A host that is not listed is `work`,
   and so is a satellite whose egress is `work`: the primary never holds the text of a work host's items.
   Listing a host as `personal` is what turns enrichment on for it:

   ```bash
   nostromo push host sendai personal     # no restart: the engine re-reads the table on each request
   ```

   ```toml
   # ~/.config/nostromo/config.toml on the primary
   [push.hosts]
   sendai = "personal"
   tokyo = "personal"
   kobe = "work"
   ```
2. **The item is not in a PHI repository.** `admin-portal` and `referral-monitor` are PHI by default. Add more
   with `push.phi_repos` (it can only grow; names are compared ignoring case). The only way to take a built-in
   name off the list is the explicit `push.phi_repos_exempt` (see
   [Exempting built-in PHI repositories](#exempting-built-in-phi-repositories)). The
   check looks at the item's repository, plan path, PR URL and the focus that queued it.
3. **The item's repository owner is known and is not a work owner.** `Carefeed` is always a work owner and
   cannot be removed; add others with `nostromo push work-owner add <owner>` or `push.work_owners` (case
   is ignored; no restart). An item with no repository, or whose owner cannot be told, shows no text.
4. **The item is not on a sensitive tag** (Teri, Fred, Huey and work-item sessions) **and was not queued from a
   work item.** A decision that names no repository is denied too.

```toml
[push]
# direct sending to Apple is set up under [push.apns]: see docs/push.md
work_owners = ["my-employer-org"]   # added to Carefeed
phi_repos = ["billing"]             # added to admin-portal and referral-monitor
```

### Exempting built-in PHI repositories

For an operator whose repositories contain no PHI, the built-in list can be loosened, and only explicitly:

```toml
[push]
phi_repos_exempt = ["admin-portal", "referral-monitor"]   # off unless set
```

- Exact repository names, compared ignoring case. No wildcards (`*`, `?`, `[`, `{`) and no empty entries: the
  config refuses to load. A name that is not on the built-in list does nothing and logs a warning.
- A name also in `push.phi_repos` stays protected (a warning is logged): what the operator added always wins.
- Off by default. With it unset the list is exactly the built-in two plus `phi_repos`.
- Audited: one INFO line at startup names the exempted repositories and the config file (names only), a
  reload that changes it logs again, and `nostromo push status` lists them.
- One function (`config::resolve_phi_repos`) builds the list for every layer, but each layer reads its own
  config file, so the key goes where that layer runs:

  | Layer | Reads | Set it in |
  |---|---|---|
  | Satellite filter (before anything leaves the satellite) | `[uplink] phi_repos` / `phi_repos_exempt` | the satellite's config (e.g. Kobe) |
  | Primary ingest re-check of satellite frames | no repository list: the satellite's profile and the sensitive tags | n/a |
  | Primary per-device forward | no repository list: the network filter and the sensitive tags | n/a |
  | Primary push detail (this document) | `[push] phi_repos` / `phi_repos_exempt` | the primary's config (e.g. Tokyo) |

  For a satellite's repository to become visible end to end, the satellite must stop withholding it
  (`[uplink]`), and, for phone notification detail, the primary must too (`[push]`).

The phone enforces the other side. The notification settings list each **personal** host with a **Show full
details** switch (**on by default**, per the PRD); a work host's row reads "Details stay on kobe" and has no
switch. The switch is kept on the phone and read by the extension, so turning it off stops enrichment for
that host on that phone at once. A decision's body ends "· answer on your Mac" only when this phone may
not answer it (`may_answer` is false or absent in the `push_detail` answer); when it may, the suffix is dropped, because
the notification's "Answer…" action opens the decision card here. The extension never adds actions or labels: the
actions belong to the notification's category, registered by the app (see `docs/push.md`, "Actions").

## Read this before listing a host as `personal`

- **Keep Carefeed checkouts, other than the two PHI repositories, off a personal host, or classify that
  host as work.** For a Carefeed repository that is not `admin-portal` or `referral-monitor`, the owner rule
  is the only guard, and it is only as good as the owner the item reports (taken from the repository's
  remote or the job's PR URL). A fork under your own account, or a remote that does not name `Carefeed`,
  reads as a personal owner, and its question or PR title would be shown. The simple and safe arrangements
  are: only personal projects on Sendai, or leave Sendai classified `work` (then no text is ever returned for it).
- **Second-order exposure.** The text of a personal-host item is whatever its author wrote, and it can mention
  work. A nostromo Mother question such as "Should the uploader skip the Carefeed ticket CORE-1234?" is a
  personal-host, personally owned item and is shown on the lock screen as written. Nothing filters meaning.
  If that matters to you, leave the host's **Show full details** switch off on devices that sit on a lock
  screen, or set iOS "Show Previews" to "When Unlocked".
- Characters that hide or reorder text (zero-width and bidirectional controls, tag characters, soft hyphens,
  fillers) are removed, line breaks end the line, and the line is cut at 140 characters. That is hygiene,
  not a content filter.

## Turn enrichment off

- **Everywhere, from the primary:** classify every host as `work` (`nostromo push host sendai work`) or
  remove the `personal` entries from `[push.hosts]`. The next request from any phone is answered without text;
  no restart and no phone change are needed. Notifications keep their fixed sentences.
- **For one host on one phone:** switch off **Show full details** for it in the phone's notification
  settings.
- **Everything push, not only enrichment:** `enabled = false` under `[push]` (no restart), or remove
  `[push.apns]`.

## What it does not do

Any paired device can ask for the text of any item it can list: item references are 64-bit random values, every
paired device is yours, and `PushWaiting` already lists them. There is no rate limit on the request (it costs the
same bounded scan as `PushWaiting`). A revoked device is refused like any other verb.

## Approvals are never enriched

An approval notification (device approvals slice 2, [device-approvals.md](device-approvals.md#push)) is never
enriched, on any host: it is sent without `mutable-content`, so the extension does not run for it, and
`push_detail` never returns text for one (`detail::text_for` is `None` for an approval and no text is ever kept for
it). What `push_detail` returns for an approval is only whether it still waits and, to a device that may answer it,
the session's tag, which the app uses to open that chat.

## The socket

The extension opens a one-shot WebSocket with the device token in the `Authorization` header, sends `hello`,
waits for the `Welcome`, sends one `subscribe` on a topic a paired device is never sent a frame on, and then
`push_detail`. The daemon hangs up on a connection whose second frame is not a `subscribe`, which is why the
extension sends one. (The phone's "Un-pair" does the same with `device_unpair_self`.)
