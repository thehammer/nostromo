# The Apple TV app (`NostromoTV`)

The TV app is a read-only wall (see [device-tv.md](device-tv.md) for the wire contract and the PRD for the
product). It is the third app target in `iOS/Nostromo.xcodeproj`, next to `Nostromo` (iOS) and the
notification extension. This first build is an empty shell: one dark screen, "Nostromo" and "Not paired yet".
Pairing, the wall and any network code come in later jobs.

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

`DaemonStore` is not available on tvOS. The TV jobs after this one (pairing, the wall) need either a read-only
store that holds the same published state without the Act key store and the senders, or a split of `DaemonStore`
into a read half (shared) and a send half (`!os(tvOS)`).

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
