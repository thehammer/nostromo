# Push notifications: sending straight to Apple

The primary's daemon tells your phone, with a push notification, when something needs you: a Mother job that
stopped to ask, a decision, a review, an approval request. It sends each one **directly to Apple's push service
(APNs)**, signed with your own APNs key. There is no relay and no cloud account.

What a notification may contain is fixed (see [`docs/prds/push-relay.md`](prds/push-relay.md), "What a notification
says"): the kind of item, the host's name, a short reference (a random job reference or a PR number), counts and ages and fixed phrases (and, for a host marked personal, a non-work repository's name). First lines of items reach the
phone another way, only for hosts you mark personal: [`docs/push-enrichment.md`](push-enrichment.md).

## Privacy note

> Notifications go from the operator's own primary machine straight to
> Apple's push service; there is no relay and no cloud account. Apple holds a
> notification it could not deliver until it expires: four hours, or the
> decision's deadline, or the approval's timeout. A notification carries only
> the kind of item, the host's name, a short reference (a random job
> reference or a PR number), counts and ages and fixed
> phrases and, for a host marked personal, a non-work repository's name;
> never a question, a title, a name, a command or a work repository's name.
> The record of what was sent is kept on the primary for seven days.

## Set up

You need an APNs **authentication key** (a `.p8` file) from your Apple developer account, its **Key ID**, your
**Team ID**, and the iOS app's **bundle id**.

1. Create the key in Apple's developer portal (Certificates, Identifiers & Profiles, Keys, enable Apple Push
   Notifications service). Download `AuthKey_<KEY_ID>.p8` once; Apple will not show it again.
2. Put it where the daemon looks, owned by the user that runs `nostromd`, with the folder private and the file
   readable by you alone. The daemon checks this and **refuses a key that is too open; it never changes a mode
   for you**:

   ```bash
   mkdir -p ~/.nostromo/push
   chmod 700 ~/.nostromo/push
   mv ~/Downloads/AuthKey_<KEY_ID>.p8 ~/.nostromo/push/
   chmod 600 ~/.nostromo/push/AuthKey_<KEY_ID>.p8
   ```

3. Add the table to `~/.nostromo/config.toml` on the primary:

   ```toml
   [push.apns]
   key_id  = "<KEY_ID>"      # 10 characters, from the key's name
   team_id = "<TEAM_ID>"     # 10 characters, your Apple developer team
   topic   = "<BUNDLE_ID>"   # the iOS app's bundle id
   # key_path = "~/.nostromo/push/AuthKey_<KEY_ID>.p8"   # the default
   ```

4. Restart `nostromd`, then check it (below).

`relay_url` and `relay_token_path` under `[push]` are **deprecated and ignored**. An old `config.toml` that still
has them loads. With `relay_url` and no `[push.apns]`, push is off and the log says so once
(`push: relay mode was removed; configure [push.apns]`); with both, the daemon sends direct and logs that
`relay_url` is ignored.

## What the app is told

The paired phone reads what is waiting with `push_waiting` and `push_detail`. Both are closed facts: never a prompt, a
label, a choice or any text an agent wrote.

* **`push_waiting` items** carry `item_ref`, `kind`, `host` and `ref`, and now, each omitted when false or none:
  `may_answer` (this device may answer the item itself), `agent_class`, `since` (when it started waiting), and for a
  decision `deadline` and `request_id`; for an approval, `tag`, and only to a device that may answer it. The list and
  the badge come from one filter, so `items.len()` always equals `badge`, and the pushes use the same filter.
* **`may_answer`** is the D1/D2 rule for a decision (the host's facts, the device holds Act and is accepted, an iPhone
  or iPad; on the primary, holding Act is being accepted), the existing eligibility for an approval, and never true for
  a Mother job or a review.
* **Live updates.** When a device's list or badge changes, the primary sends `push_waiting` to that device's open
  connections, at most once a second per device and within a few seconds of the change. Badge-only pushes to Apple are
  unchanged.
* **`push_detail`** adds `may_answer`, `request_id` (a decision) and `ended` for an item that stopped waiting within
  the last ten minutes: `{ how: answered | dismissed | timed_out | cancelled | ended, by_device?, by_host?, at }`. After
  ten minutes it is plain stale (`waiting: false`). The primary does not learn who answered an approval, so an
  approval's ending is `ended` with `by_host`. An approval's ending is told only to a device that could still answer
  on its host (the same rule as while it waited). `by_device` is the one free-text field: the answering device's own
  name, with control characters stripped and dropped when empty or longer than 64 characters.
* None of these fields reaches Apple, the sent log or `devices.json`.

## Actions

Two notifications carry one action button each. Both open the app (`.foreground`); nothing is answered from the
banner.

* **Decision: "Answer…".** Opens the decision card, or the Waiting on you list if the decision has ended (the same route
  as tapping the notification).
* **Approval: "Deny".** Destructive and needs an unlocked device. It opens the app on a **Deny-only confirm**, which lists
  every request of the session the primary named for THIS notification, read-only, with one button, "Deny N requests".
  Nothing is signed until that button is pressed and a **fresh** Face ID is passed (a new prompt for each press, even
  while a Send session is open, never the session's own); that one Face ID then signs one `deny` per request, from this
  device. The Mac shows "Denied from <device>", and the notification is replaced by a local one saying the same.
  A Deny never guesses the session: if the primary does not name one for this item (it ended, or could not be asked)
  the screen refuses and says why or how it ended ("Answered from …", "Timed out"); it never lists another session's
  requests.
* **There is no Allow action**, on any category or device. Allow stays on the approval card inside the session's chat.
* **The Deny screen waits its turn.** It is held while a Face ID, grant or pairing prompt is up or the app is not in
  front, closes the decision and item sheets first, and takes one Deny at a time (a second tap is ignored while one is
  waiting or on screen). A Deny that waited more than 30 seconds is dropped: it would list a later state than the tap.
* **Failures are said at once, and truthfully.** If Deny cannot be delivered (the primary is unreachable, nothing is
  waiting, the cards did not load within 20 seconds, it timed out, it was refused) the screen says which and a local
  notification (no actions) says the same; its body is always one fixed phrase, never a word of a request. "Nothing was
  sent" is said only when nothing was transmitted. A deny that may have reached the Mac (the link dropped after it was
  sent, its minute ran out after it was sent, or no result came back within 65 seconds) says "may have reached <host>"
  and to check on your Mac. Some denied and some not reads "Denied N of M" with the first failure in card order, and
  replaces the original notification. Nothing is retried in the background. A request already answered shows who
  answered and changes nothing. A cancelled Face ID sends nothing and leaves the screen up.
* **"Answer…" has no local notice.** A failed answer is shown on the decision card; the notices above are Deny's.

### Why Deny opens the app

The hope was that Deny would complete from the banner. It cannot:

1. **Face ID cannot run in the background.** An action without `.foreground` runs the app in the background, where
   LocalAuthentication cannot present its prompt. The Act key requires user presence (`[.privateKeyUsage,
   .userPresence]`) and the app allows no reuse (`touchIDAuthenticationAllowableReuseDuration = 0`). The only background
   route would reuse the device-unlock biometric (up to 300 s), which is a policy change and fails after a passcode unlock.
2. **The watch.** iPhone notification actions are mirrored to a paired Apple Watch, and `UNNotificationResponse` does not
   say which device the tap came from. A background Deny tapped on the wrist would be signed by the phone. With
   `.foreground`, a tap on the watch can at most leave the Deny screen waiting on the phone: nothing is sent, and no
   result is shown that did not happen.

If the operator later prefers the unlock-reuse route, that is a separate change.

## Check it

```bash
nostromo push status      # what the daemon says, and each phone's last result
nostromo push test <device>   # one fixed notification: "Nostromo test", with this host's name
```

`push status` shows the mode, the key by a fingerprint of its Key ID only (never the key, the id or a token), your
team and topic, how old the provider token is, any cooldown, whether Apple has refused the credentials, and per
phone the environment it reported, the one confirmed, the last result and the last delivery. With the daemon not
running it says so and reads the key and the device files itself (it checks, it does not change anything).

`push test` prints one line and exits 0 only when Apple accepted it: `delivered (sandbox)`,
`rejected 400 BadTopic`, `unreachable (cooling down)`, `off: permissions`. A device gets one test a minute.
Only a shell on the primary can run either (the operator app and other local processes); a paired phone, a TCP
peer and a satellite are refused.

## Sandbox and production

Apple has two push hosts. A build installed from Xcode registers a **sandbox** token; TestFlight and App Store
builds register a **production** one. The phone reports which it believes. If Apple answers `BadDeviceToken` for the
reported one, the daemon tries the other host **once**; if that accepts it, the environment is confirmed and
remembered for that phone (`confirmed` in `push status`), and later sends go straight there. A token both hosts
refuse is forgotten until the phone registers again.

## Troubleshooting, by result

| `push status` / `push test` says | What it means | What to do |
|---|---|---|
| `off: missing` | no key file at `key_path` | check the file name and `[push.apns]` |
| `off: permissions` | the key is readable by others | `chmod 600` the file |
| `off: dir_permissions` | the key's folder is open to others | `chmod 700` the folder |
| `off: owner` | the file or folder is not owned by the daemon's user | `chown` it to that user |
| `off: not_regular` | the path is a symlink or not a file | put the real file there |
| `off: too_large`, `not_p256_pkcs8` | not an APNs `.p8` key | download the key again |
| `off: config_incomplete` | `key_id`, `team_id`, `topic` or `key_path` invalid | fix `[push.apns]` |
| `off: relay_removed` | only the removed `relay_url` is set | add `[push.apns]` |
| `off: not_configured` | no `[push.apns]` | set it up as above |
| `off: disabled` | `enabled = false` under `[push]` | remove it |
| `rejected 403 ...` / credentials refused | Apple refused the key or team; sends pause for an hour | check `key_id`, `team_id`, that the key has APNs enabled |
| `rejected 400 BadTopic` / `TopicDisallowed` | `topic` is not the app's bundle id, or the key is not for it | fix `topic` |
| `dead token` | Apple says the phone's token no longer works | open the app so it registers again |
| `unreachable (cooling down)` | Apple was not reached; the daemon waits and backs off | wait, then `push test` |
| `rate limited` | a second test inside a minute | wait a minute |
| `unknown device` | no registered device has that name | check the device name |

A notification Apple could not reach is **not retried**: the next change of state is the retry. The sent log on the
phone shows such a line as *Apple unreachable*.
