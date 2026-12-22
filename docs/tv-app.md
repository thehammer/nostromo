# The Apple TV app (`NostromoTV`)

The TV app is a read-only wall (see [device-tv.md](device-tv.md) for the wire contract and the PRD for the
product). It is the third app target in `iOS/Nostromo.xcodeproj`, next to `Nostromo` (iOS) and the
notification extension. It pairs with a Nostromo server (see [Pairing](#pairing)); the wall comes in a later job.

## Read-only by construction

`NostromoKit` builds for tvOS (`.tvOS(.v17)` in `Shared/NostromoKit/Package.swift`), but the files that touch the
Secure Enclave or LocalAuthentication, push and notification APIs, or send a state-changing verb are wrapped in
`#if !os(tvOS)` and are not compiled there:

- the Act key store and signing session (`Act/ActKeyStore.swift`, `Act/ActSession.swift`, `Act/DeviceActStore.swift`,
  `Act/DeviceActClient.swift`), the senders (`Act/DecisionActions.swift`, `Act/PerriQueueActions.swift`,
  `Act/HostedChatActions.swift`) and the view models and helpers that only compile with them
  (`Act/ActViewModels.swift`, `Act/DenyAllModel.swift`, `Images/ScreenshotOffer.swift`,
  `Images/SendChooser.swift`);
- push and notification code (`Push/NotificationActions.swift`, `Push/NotificationEnricher.swift`,
  `Push/NotificationContentComposer.swift`, `Push/DenyTarget.swift`, `Push/PushModel.swift`,
  `NeedsYou/NeedsYouNotifier.swift`, `NeedsYou/ApprovalsNeedsYou.swift`);
- `Store/DaemonStore.swift` (it constructs the Secure Enclave key store and the senders) and the extensions of it
  in `Store/WaitingList.swift` and `Store/SessionNeedsYou.swift`.

Wire and pure model types in `Act/`, `Push/` and `NeedsYou/` stay on tvOS. `TvOSSurfaceTests` (runs on macOS)
pins the explicit list above (plus `Store/TranscriptStore.swift` and `Store/HostedChatStore.swift`, which send
session attach/detach/send/control/spawn) and fails when any other Kit file that tvOS compiles, or any file under
`iOS/NostromoTV`, mentions Secure Enclave, LocalAuthentication, `UNUserNotificationCenter` or push registration.
It also checks senders against an allowlist mirroring the daemon's Apple TV list (`kind_allows` in
`src/ipc/peer.rs`: Hello, Subscribe, Ping, SessionList, FocusList, DeviceUnpairSelf) plus the pairing messages
(`ClientPairCheck`, `ClientPair`): any other `Client…(` construction in tvOS code fails. Two Kit files are
excepted in the test with a written reason: `Transport/DeviceSecurer.swift` and
`Transport/WebSocketPushDetailTransport.swift`.

`DaemonStore` is not available on tvOS. The TV jobs after this one (the wall) need either a read-only
store that holds the same published state without the Act key store and the senders, or a split of `DaemonStore`
into a read half (shared) and a send half (`!os(tvOS)`).

## Pairing

The TV starts pairing (`docs/device-tv.md` T2): no QR and no typing on the TV. The flow is `TvPairingFlow` in
`Shared/NostromoKit/Sources/NostromoKit/Pairing/TvPairing.swift`; the screens are in `iOS/NostromoTV`.

Screen states:

- **Server list**: Nostromo servers found by Bonjour; pick one. Names are cleaned (control, newline and bidi
  characters removed, at most 64 characters).
- **Code**: the six-digit code, split for reading ("482 913"), the server's key fingerprint
  (`Server key 4F2A 91C3 7B10 E5D2`) and the instruction
  "Approve this on your Nostromo server: `nostromo device approve 482913`". The command takes the code as one
  argument, so the instruction shows it unsplit.
- **Expired**: "This code expired." with **New code**.
- **Couldn't reach the server**: "Couldn't reach the server." with **Try again**.
- **Key changed**: "The server's key changed. Start again." with **Start again**.
- **Declined**: "Pairing was declined." with **Try again**.
- **Rate limited**: "Too many Apple TVs are waiting. Try again in N s." (at most 3 requests are open).
- **Not a Nostromo server**: "That isn't a Nostromo server."
- **Paired / not paired**: the root shows "Paired" with the server's name, or "Not paired yet".
- **"This Apple TV is no longer paired"**: after a `401` (revoked or unknown token); **Pair again** goes back
  to the server list.
- **Settings ▸ "Unpair this Apple TV"**: calls `/v1/tv/unpair`, then forgets the pairing. If the server is
  unreachable the TV stays paired and says so.

Polling and expiry:

- The TV polls about once a second. A poll that fails without a verdict backs off: 1 s, 2 s, 5 s, then 10 s for
  each further miss in a row; a good poll resets it. After 8 missed polls in a row it shows "Couldn't reach
  the server."
- Expiry is local: the code ends as expired when the TV's clock passes the server's `expires_at_ms`, without
  another poll. The reply from `pair/start` carries no server time, so the deadline is the server's absolute
  time compared with the TV's clock: a TV clock more than the code's five minutes ahead shows every code as
  expired at once. (Known limit; the fix needs a server time on the wire.)
- Answers to an older request (approved, denied, expired, key changed) are discarded when a newer request or a
  reset has taken over the screen.

Trust on first use: the TV has no way to know the server's key beforehand, so the first TLS contact
(`pair/start`) captures it, and every later request (polls, the paired session) is pinned to that key. A
man-in-the-middle at that first contact would hand the TV its own key. The defence is the **fingerprint**: the
TV shows it under the code, and the person approving compares it with the fingerprint the primary shows before
typing the code. A mismatch means do not approve. Only the TV may do this; the phone, watch and Mac pin from
the start.

`tests/ios_policy/test_tv_first_use_policy.py` enforces that: only `Pairing/TvPairing.swift`,
`Transport/TvFirstUsePin.swift` and `Transport/TvHttpClient.swift` may name `captureFirstUse` or
`TvFirstUsePinDelegate`, across every product Swift file under `iOS/`, `macOS/` and `Shared/*/Sources`. Run it
with `python3 -I -m unittest discover -s tests/ios_policy -v`. It sits beside the `TvOSSurfaceTests` source
scan, which keeps the TV read-only.

## Build

```sh
make kit-build-tvos     # NostromoKit for the tvOS Simulator
make tv-build           # the NostromoTV app, no signing
```

Both put derived data under `/Volumes/Scratch` when present (else `$TMPDIR`; `$RUNNER_TEMP` on CI) and delete it
afterwards. An agent, or anyone with a pushed branch, runs them through PR checks instead:
`make ci-remote ONLY=tv`.

## Run

Open `iOS/Nostromo.xcodeproj` in Xcode, pick the `NostromoTV` scheme and an Apple TV simulator, and run. The
target has no signing identity committed: automatic signing, and you choose a team in Xcode when running on a
device. Signing, App Store Connect and TestFlight are not set up here.

## Bundle identifier

`NostromoTV` and the iOS app both read `APP_BUNDLE_IDENTIFIER` (a project-level build setting), so one App Store
Connect record carries both (universal purchase) and a later rename changes one setting.

## Icon

The tvOS App Icon & Top Shelf Image stack in `iOS/NostromoTV/Assets.xcassets` uses placeholder layers (a flat dark
back layer and an empty front layer); the shipped icon artwork (`iOS/Nostromo/AppIcon.icon`) is not rasterised
into the layers yet.

Limit of the sender scan: it matches `Client…(`, `Client….init(` and `Client… (` constructions only. A TV-defined
`Encodable` passed straight to `send` is not caught; the daemon's `kind_allows` enforces the Apple TV allowlist.
