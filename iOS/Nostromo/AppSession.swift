// Nostromo iOS — AppSession.swift
//
// The app's root state: no credential -> Pair with Nostromo; credential -> the tabs over a
// `WebSocketClient`, hydrated from the last-known content; the server says "not paired" -> the
// no-longer-paired screen. It owns the one `DaemonStore` and the Keychain credential.
//
// The one transition with an order that matters is `notPaired` (PRD-AC27, W11-7):
//   1. clear the Keychain credential,
//   2. wipe the store, which empties memory and deletes the cache file,
//   3. only then show the screen.
//
// A paired launch on a locked phone (Siri's "what needs me", the watch) makes no store and no socket:
// the protected caches cannot be read then. They start when the app can be used (`startIfDeferred`).
//
// TLS (T3): the credential carries the primary's pin. The client, the pairing flow, the notification
// extension and the unpairer all take it from the Keychain item (a pinned pairing is only ever used on
// `wss://` with that pin). Securing an existing pairing ("Secure this iPhone") is driven by
// `PairingFlowModel` / `DeviceSecurer`; this session restarts the client on the new token.

import SwiftUI
import UIKit
import Combine
import LocalAuthentication
import NostromoKit

@MainActor
final class AppSession: ObservableObject, PairingSideEffects {

    enum Phase: Equatable {
        case unpaired
        case paired
        case noLongerPaired
    }

    @Published private(set) var phase: Phase = .unpaired
    @Published private(set) var store: DaemonStore?
    /// Push notifications (W13): present over the WebSocket transport, not the legacy TCP one.
    @Published private(set) var push: PushModel?
    /// A valid `nostromo://pair` link that arrived and has not been used yet.
    @Published var pendingLink: PairLink?
    /// Set when a pairing link was malformed. Nothing was sent.
    @Published var linkError: String?
    /// Where an Approval notification or `nostromo://approval` link asked to go, until the Sessions tab
    /// has opened it. Never carries request text: the chat's own card shows that.
    @Published var approvalChat: ApprovalChatTarget?
    /// An approval route that asks only for the Sessions list.
    @Published var approvalQueueRequested = false
    /// What the pending route was asked for, and when: resolved again when it fires (after a hold).
    private(set) var approvalHeld: ApprovalRoute.Held?
    /// True while a tapped approval asks the primary where it waits (up to a few seconds).
    @Published var approvalOpening = false
    /// A decision asked to be shown (`openDecision`), until the app's sheet has taken it. Carries ids only.
    @Published var decisionRequested: DecisionRef?
    /// One of Perri's decisions tapped in the Queue tab, until the Perri tab has scrolled to its card.
    @Published var perriDecisionRequested: DecisionRef?
    /// The Macs whose "Done (N)" decisions are open in the Perri tab, while the app runs.
    @Published var perriDoneOpen: Set<String> = []
    /// Bumped when a route is about to open: the app's own non-critical sheets close themselves.
    @Published var dismissSheetsTick = 0
    private var approvalWatch: AnyCancellable?
    /// An approval notification's Deny action waiting for its turn (a prompt, another sheet or the app not in
    /// front; `DenyDelivery`), and the one on screen until its confirm is closed. Neither signs anything.
    @Published var denyPending: DenyRequest?
    @Published var denyRequest: DenyRequest?
    private var denyWatch: AnyCancellable?
    /// Bumped when a notification asks for the Waiting on you list: the app shows the first waiting home's tab.
    @Published private(set) var waitingListTick = 0
    private var tapWatches: [AnyCancellable] = []
    /// "Paired as <name>" is up until the first Mother frame arrives, or 1.5 s, whichever is later.
    @Published private(set) var successName: String?
    /// Shown on the pairing start screen until the next pairing (PRD AC31), after an un-pair that could
    /// not reach the server.
    @Published private(set) var forgottenNotice: String?
    /// The credential as last read (Settings ▸ Connection redraws when the client secures it).
    @Published private(set) var credentialRevision = 0
    /// "Securing didn't finish. Scan a new code to try again.": the rotation's new token was refused
    /// before it worked and the old one was restored.
    @Published var securingNotice: String?
    /// A banner asked for Settings ▸ Connection.
    @Published var connectionSettingsRequested = false
    /// The primary's `Welcome.features` lists `tls_v1`: a UI hint only, never a pin.
    @Published private(set) var serverOffersTLS = false
    /// The server at the address shows another key than the pinned one: Settings ▸ Connection offers
    /// to secure this device again.
    @Published private(set) var serverKeyChanged = false
    private var rotationWatch: AnyCancellable?
    /// WatchConnectivity with this phone's Apple Watch app ("Add Apple Watch", and the watch's one relayed
    /// request). Made last in `init`: it reads this session.
    private(set) var watchLink: WatchLink?
    /// When the watch is woken to refresh, and the record of those wakes. Made with `watchLink`.
    private(set) var watchNudger: WatchNudger?
    private var waitingWatch: AnyCancellable?

    let credentials: DeviceCredentialStore
    private let cache: ContentCache
    /// The read-only hosted chat's transcripts. Wiped with the rest on revoke and un-pair, and here
    /// directly because a cold launch into "not paired" has no store to wipe it.
    private let chatCache: HostedChatCache
    /// Unsent message text of the Act tier, per focus. Wiped with the rest on revoke and un-pair, and
    /// here directly because a cold launch into "not paired" has no store to wipe it.
    private let actDrafts: ActDraftStore
    private var client: WebSocketClient?
    /// False while the phone is locked.
    private let protectedDataAvailable: @MainActor () -> Bool
    /// The unlock after a locked launch.
    private var unlockWatch: AnyCancellable?
    /// The screen locking ends the Act session (`protectedDataWillBecomeUnavailable`).
    private var protectedDataWatch: AnyCancellable?
    /// Memory pressure: chats not on screen let go of their pictures.
    private var memoryWatch: AnyCancellable?
    /// The scene phase as last reported, so a store made after it is told too.
    private var lastScenePhase: ScenePhase = .inactive
    private var stateWatch: AnyCancellable?
    private var successTask: Task<Void, Never>?

    var kind: DeviceKindWire { DeviceKindWire.current }
    var kindName: String { kind == .ipad ? "iPad" : "iPhone" }

    init(credentials: DeviceCredentialStore = KeychainDeviceCredentialStore(),
         cache: ContentCache = ContentCache(url: ContentCache.defaultURL()),
         chatCache: HostedChatCache = HostedChatCache(url: HostedChatCache.defaultURL()),
         actDrafts: ActDraftStore = ActDraftStore(url: AppSession.actDraftsURL()),
         protectedDataAvailable: @escaping @MainActor () -> Bool = { UIApplication.shared.isProtectedDataAvailable }) {
        self.credentials = credentials
        self.cache = cache
        self.chatCache = chatCache
        self.actDrafts = actDrafts
        self.protectedDataAvailable = protectedDataAvailable
        unlockWatch = NotificationCenter.default
            .publisher(for: UIApplication.protectedDataDidBecomeAvailableNotification)
            .sink { [weak self] _ in self?.startIfDeferred() }
        protectedDataWatch = NotificationCenter.default
            .publisher(for: UIApplication.protectedDataWillBecomeUnavailableNotification)
            .sink { [weak self] _ in self?.store?.protectedDataWillBecomeUnavailable() }
        memoryWatch = NotificationCenter.default
            .publisher(for: UIApplication.didReceiveMemoryWarningNotification)
            .sink { [weak self] _ in self?.store?.memoryPressure() }
        launch()
        let link = WatchLink(primary: { [weak self] in self?.watchPrimary })
        let nudger = WatchNudger(link: link, record: WatchWakeRecord())
        link.nudger = nudger
        watchLink = link
        watchNudger = nudger
    }

    /// Where the watch's relayed request goes: this phone's own server and pin. Nil when not paired.
    private var watchPrimary: WatchLink.Primary? {
        guard phase == .paired, ConnectionSettings.transport == .webSocket,
              let address = ConnectionSettings.lastAddress, let credential = credentials.load() else { return nil }
        return WatchLink.Primary(server: TvServer(host: address, port: ConnectionSettings.webSocketPort),
                                 pin: credential.serverPin)
    }

    // MARK: - Launch

    private func launch() {
        if ConnectionSettings.transport == .legacyTCP {
            let (host, port) = ConnectionSettings.load()
            store = DaemonStore(client: NetworkClient(host: host, port: port))
            phase = .paired
            store?.start()
            return
        }
        // A credential with no saved address (the app was deleted and reinstalled: the Keychain
        // item survives, UserDefaults does not) is deleted here, so no pairing link can ask for it.
        guard let resume = credentials.resumeOrDiscardOrphan(address: ConnectionSettings.lastAddress) else {
            chatCache.wipe()               // a cold launch into "not paired" leaves no transcripts
            actDrafts.wipe()               // nor unsent messages
            phase = .unpaired
            return
        }
        guard protectedDataAvailable() else {
            phase = .paired                // paired, with no store and no socket yet
            return
        }
        resumePaired(credential: resume.credential, address: resume.address)
    }

    private func resumePaired(credential: DeviceCredential, address: String) {
        chatCache.pruneExpired()           // old transcripts go even if no chat is opened
        startPaired(credential: credential, address: address, port: ConnectionSettings.webSocketPort)
    }

    /// The store and socket a locked launch left for later.
    private func startIfDeferred() {
        guard phase == .paired, store == nil, ConnectionSettings.transport == .webSocket,
              let resume = credentials.resumeOrDiscardOrphan(address: ConnectionSettings.lastAddress) else { return }
        resumePaired(credential: resume.credential, address: resume.address)
    }

    private func startPaired(credential: DeviceCredential, address: String, port: UInt16) {
        // The client reads the Keychain item for every attempt: after a rotation (or a 4002) it uses
        // the current token, and a pinned credential only ever connects `wss://` with its pin.
        let client = WebSocketClient(host: address, port: port, credential: credential, credentialStore: credentials)
        let credentials = self.credentials
        let store = DaemonStore(client: client, cache: cache, chatCache: chatCache,
                                actCredential: { credentials.load() }, actDrafts: actDrafts)
        store.scenePhaseChanged(to: lastScenePhase)
        self.client = client
        self.store = store
        // The extension reads the address, the host classes and the "Show full details" switches
        // from the App Group (never a token), and runs only for a device that says it has it.
        let shared = SharedPushState.app
        shared.address = SharedPushState.Address(host: address, port: port)
        let push = PushModel(transport: client, capabilities: PushCapabilitiesWire(nse: true, approvals: true), shared: shared,
                             saved: store.savedWaiting)
        self.push = push
        PushCoordinator.shared.model = push
        // Only a changed LIVE list: the saved one never sends.
        waitingWatch = push.waitingChanged.sink { [weak self] _ in self?.watchNudger?.changed() }
        approvalWatch = push.$approvalTapped.compactMap { $0 }.sink { [weak self, weak push] payload in
            push?.approvalTapped = nil
            Task { await self?.routeApproval(payload) }
        }
        denyWatch = push.$denyRequested.compactMap { $0 }.sink { [weak self, weak push] payload in
            push?.denyRequested = nil
            guard let self, DenyDelivery.accepts(held: self.denyPending != nil, onScreen: self.denyRequest != nil) else { return }
            self.denyPending = DenyRequest(payload: payload, since: Date())
        }
        tapWatches = [
            push.$decisionTapped.compactMap { $0 }.sink { [weak self, weak push] tap in
                push?.decisionTapped = nil
                self?.openDecision(host: tap.host, requestId: tap.requestId)
            },
            push.$listRequested.filter { $0 }.sink { [weak self, weak push] _ in
                push?.listRequested = false
                self?.waitingListTick += 1
            },
        ]
        stateWatch = client.$state.sink { [weak self] state in
            if case .serverKeyChanged = state { self?.serverKeyChanged = true }
            else if state == .connected { self?.serverKeyChanged = false }
            if case .notPaired = state { self?.handleNotPaired() }
        }
        rotationWatch = client.$credentialRevision.combineLatest(client.$securingDidNotFinish, client.$serverFeatures)
            .sink { [weak self, weak client] _, didNotFinish, features in
                guard let self else { return }
                self.credentialRevision += 1
                self.serverOffersTLS = features.contains("tls_v1")
                if didNotFinish {
                    self.securingNotice = SecurityCopy.securingDidNotFinish
                    client?.acknowledgeSecuringNotice()
                }
            }
        phase = .paired
        client.start()
    }

    /// The server said this device is not paired (revoked, or a server that never heard of it).
    private func handleNotPaired() {
        guard phase == .paired else { return }
        client?.stop()
        try? credentials.clear()           // 1. the credential
        store?.wipeAll()                   // 2. memory, then the cache file; the Act key and session too
        chatCache.wipe()                   //    and the transcripts, with or without a store
        actDrafts.wipe()                   //    and the unsent messages
        watchLink?.clearSnapshot()         //    and the snapshot held for the watch
        watchNudger?.reset()               //    and the record of wakes
        store = nil
        push = nil
        PushCoordinator.shared.reset()
        client = nil
        stateWatch = nil
        rotationWatch = nil
        DiagController.shared.pairingEnded()
        phase = .noLongerPaired            // 3. the screen
    }

    /// `Application Support/Nostromo/act-drafts.json`, beside the content cache.
    nonisolated static func actDraftsURL() -> URL {
        ContentCache.defaultURL().deletingLastPathComponent().appendingPathComponent("act-drafts.json")
    }

    // MARK: - Foreground

    private var backgroundedAt: Date?

    /// Coming back from the background reconnects (after a while away) with `resume`, so what the
    /// daemon published in the meantime is replayed, or a `gap` says it cannot be (W12).
    func scenePhaseChanged(_ phase: ScenePhase) {
        lastScenePhase = phase
        // Only `.background` ends the Act session; `.inactive` (Control Center, a banner, the Face ID
        // sheet, Split View) is passed on so a send waits for the sheet and never ends the session.
        store?.scenePhaseChanged(to: phase)
        switch phase {
        case .background:
            backgroundedAt = Date()
            chatCache.flush()
        case .active:
            chatCache.pruneExpired()
            if let since = backgroundedAt {
                client?.foreground(backgroundedFor: Date().timeIntervalSince(since))
            }
            backgroundedAt = nil
            startIfDeferred()              // after `foreground`: a new client has nothing to resume
        default:
            break
        }
    }

    // MARK: - Settings

    var credential: DeviceCredential? { credentials.load() }
    var serverAddress: String { ConnectionSettings.lastAddress ?? "" }
    var serverPort: UInt16 { ConnectionSettings.webSocketPort }

    /// Changing the address keeps the pairing; the same credential reconnects there (PRD-AC33). If
    /// the new address answers "not paired", `handleNotPaired` takes it from there.
    func changeAddress(to address: String, port: UInt16) {
        ConnectionSettings.saveAddress(host: address, webSocketPort: port)
        SharedPushState.app.address = SharedPushState.Address(host: address, port: port)
        client?.host = address
        client?.port = port
    }

    /// Un-pair: ask the server to forget this device if it can be reached, then forget everything
    /// locally either way (PRD-AC31).
    func unpair() async {
        guard let credential = credentials.load() else { return }
        let reached = await DeviceUnpairer.unpair(host: serverAddress, port: ConnectionSettings.webSocketPort,
                                                  credential: credential)
        client?.stop()
        try? credentials.clear()
        store?.wipeAll()
        chatCache.wipe()
        actDrafts.wipe()
        watchLink?.clearSnapshot()
        watchNudger?.reset()
        store = nil
        push = nil
        PushCoordinator.shared.reset()
        client = nil
        stateWatch = nil
        rotationWatch = nil
        DiagController.shared.pairingEnded()
        forgottenNotice = reached ? nil : PairingCopy.forgotten(kind: kindName)
        phase = .unpaired
    }

    func setTransport(_ transport: ConnectionSettings.Transport) {
        guard transport != ConnectionSettings.transport else { return }
        watchLink?.clearSnapshot()
        client?.stop()
        store?.stop()
        store = nil
        push = nil
        PushCoordinator.shared.reset()
        client = nil
        stateWatch = nil
        ConnectionSettings.transport = transport
        launch()
    }

    // MARK: - Pairing

    /// Pairing is TLS only: every pairing socket is pinned to the key from the QR's `fp` or the key the
    /// operator compared.
    func makePairingModel() -> PairingFlowModel {
        PairingFlowModel(kind: kind, credentials: credentials, effects: self) { address, port, pin in
            PairingClient(host: address, port: port, pin: pin)
        }
    }

    /// `nostromo://pair?...`: a valid link goes straight to the confirmation step; a malformed one
    /// shows an error and sends nothing (PRD-AC6, W11-11).
    func handle(url: URL) {
        guard url.scheme?.lowercased() == "nostromo" else { return }
        if url.host?.lowercased() == "approval" {
            // A malformed approval link does nothing; a good one only names where to look.
            if let link = ApprovalLink.parse(url) {
                let request = ApprovalRoute.Request.link(link)
                open(request.resolve(context: approvalContext()), request: request)
            }
            return
        }
        switch PairLink.parse(url) {
        case .success(let link):
            linkError = nil
            pendingLink = link
        case .failure:
            pendingLink = nil
            linkError = "That isn't a valid Nostromo pairing link."
        }
    }

    /// Asks the primary for one item's detail, with the credential's current token and pin read now
    /// (pinned `wss://` for a secured pairing). `nil` when there is no pairing or no answer.
    private func fetchPushDetail(itemRef: String) async -> PushDetailWire? {
        guard let address = SharedPushState.app.address, let credential = credentials.load() else { return nil }
        let transport = WebSocketPushDetailTransport(host: address.host, port: address.port, credential: credential)
        return await PushDetailFetcher(transport: transport).fetch(itemRef: itemRef)
    }

    /// A tapped Approval notification: ask the primary where it waits (the app, never the extension),
    /// then open that session's chat on that host (on the Sessions tab) or the Sessions list. A host the phone does not know (yet)
    /// gets a few seconds to appear; after that the item sheet says the machines are unreachable. The
    /// route NEVER falls back to the primary's own chat. `approvalOpening` is the "Opening…" state.
    func routeApproval(_ payload: PushPayload) async {
        approvalOpening = true
        defer { approvalOpening = false }
        let (route, detail) = await resolveApprovalRoute(payload)
        if route == .unavailable {
            push?.tapped = payload   // the item sheet's "Your machines are unreachable", kind and host only
        } else {
            open(route, request: .notification(payload, detail))
        }
    }

    /// Where `payload`'s session is (the primary's answer, with the few seconds a host or session gets to
    /// appear in the store). Opens nothing: `routeApproval` opens it, the Deny-only confirm reads its cards.
    /// Which session a Deny may open on: only the one the primary named for THIS item (`DenyTarget`), with the
    /// few seconds a host or session gets to appear in the store. It never guesses and never falls back.
    func resolveDenyTarget(_ payload: PushPayload) async -> DenyTarget {
        let detail = payload.resolved ? nil : await fetchPushDetail(itemRef: payload.item)
        var target = DenyTarget.resolve(payload: payload, detail: detail, context: approvalContext())
        var waits = 0
        while store != nil, waits < 12, target == .awaiting, !Task.isCancelled {
            try? await Task.sleep(nanoseconds: 250_000_000)
            target = DenyTarget.resolve(payload: payload, detail: detail, context: approvalContext())
            waits += 1
        }
        if target == .awaiting { return .failed(store?.connectionState == .connected ? .unresolved : .unreachable) }
        return target
    }

    func resolveApprovalRoute(_ payload: PushPayload) async -> (route: ApprovalRoute, detail: PushDetailWire?) {
        let detail = payload.resolved ? nil : await fetchPushDetail(itemRef: payload.item)
        // The host (and the session the primary named) get a few seconds to appear in the store.
        var route = ApprovalRoute.resolve(payload: payload, detail: detail, context: approvalContext())
        var waits = 0
        while !payload.resolved, store != nil, waits < 12,
              route == .unavailable || ApprovalRoute.awaitsNamedTag(payload: payload, detail: detail, context: approvalContext()) {
            try? await Task.sleep(nanoseconds: 250_000_000)
            route = ApprovalRoute.resolve(payload: payload, detail: detail, context: approvalContext())
            waits += 1
        }
        return (route, detail)
    }

    private func open(_ route: ApprovalRoute, request: ApprovalRoute.Request) {
        approvalHeld = ApprovalRoute.Held(request: request, since: Date())
        switch route {
        case .chat(let host, let tag):
            approvalChat = ApprovalChatTarget(host: host, tag: tag)
        case .queue:
            approvalQueueRequested = true
        case .unavailable:
            linkError = store == nil ? "Pair this phone first." : "Your machines are unreachable."
        }
    }

    /// What the store knows, as `ApprovalRoute.Context.make` filters it to what a person could open by hand.
    func approvalContext() -> ApprovalRoute.Context {
        guard let store else { return ApprovalRoute.Context(waiting: [], connected: false) }
        let rows = store.mergedQueue(primaryName: HostNames.primary).compactMap { row -> (host: String?, tag: String)? in
            guard row.kind == .approval, let tag = row.tag else { return nil }
            return (row.host, tag)
        }
        return ApprovalRoute.Context.make(hosts: store.hostEntries(primaryName: HostNames.primary), approvalRows: rows,
                                          hostedFocuses: store.hostedFocuses,
                                          connected: store.connectionState == .connected)
    }

    /// The route to open now: the held request resolved again against the store as it is NOW; nil (and
    /// nothing opens) when the hold outlived its lifetime. Clears the pending route either way.
    func takeApprovalRoute() -> ApprovalRoute? {
        defer { approvalHeld = nil; approvalChat = nil; approvalQueueRequested = false }
        return approvalHeld?.fire(now: Date(), context: approvalContext())
    }

    func dismissSuccess() { successName = nil }

    // MARK: - PairingSideEffects

    var currentServer: (address: String, port: UInt16)? {
        guard let address = ConnectionSettings.lastAddress else { return nil }
        return (address, ConnectionSettings.webSocketPort)
    }

    func stopCurrentClient() { client?.stop() }
    func restartCurrentClient() { client?.start() }
    func wipeContent() { store?.wipeAll(); chatCache.wipe(); watchLink?.clearSnapshot() }

    func unpairFromOldServer(address: String, port: UInt16, credential: DeviceCredential) async {
        _ = await DeviceUnpairer.unpair(host: address, port: port, credential: credential)
    }

    /// An Act device signs the rotation with its Act key (one Face ID prompt); a View-only one sends no
    /// proof.
    var rotationSigner: RotationSigner? {
        guard let store, store.deviceActStore.tier == .act else { return nil }
        return ActRotationSigner(session: store.actSession, reason: SecurityCopy.faceIDReason(kind: kindName))
    }

    /// The pairing was secured (the new token is saved): reconnect with it, at the code's address.
    func didSecure(address: String, port: UInt16) {
        if address != serverAddress || port != serverPort {
            changeAddress(to: address, port: port)
        }
        client?.stop()
        client?.start()
        credentialRevision += 1
    }

    /// A banner's Settings button.
    func openConnectionSettings() { connectionSettingsRequested = true }

    /// Shows the decision card for `requestId` on `host` (nil or empty: the primary's own). The one entry
    /// point for a row, a notification or a link that opens a decision. An id this phone does not know shows
    /// nothing (the app presents a card only for a decision it holds or one that just ended).
    func openDecision(host: String?, requestId: String) {
        decisionRequested = DecisionRef(host: host, requestId: requestId)
    }

    func didPair(_ credential: DeviceCredential, address: String, port: UInt16) {
        watchLink?.clearSnapshot()
        client?.stop()
        store?.stop()
        ConnectionSettings.saveAddress(host: address, webSocketPort: port)
        pendingLink = nil
        forgottenNotice = nil
        DiagController.shared.pairingEnded()
        startPaired(credential: credential, address: address, port: port)
        successName = credential.name
        // Hand over to the tabs once the first Mother frame has arrived, or after 1.5 s, whichever is later.
        successTask?.cancel()
        successTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            while let self, !Task.isCancelled, self.successName != nil {
                if self.store?.motherJobsReceived == true || self.store?.connectionState != .connected { break }
                try? await Task.sleep(nanoseconds: 100_000_000)
            }
            self?.successName = nil
        }
    }
}

/// Signs the rotation bytes once with the Act key: a fresh Face ID prompt, never the open session's.
struct ActRotationSigner: RotationSigner {
    let session: ActSession
    let reason: String

    @MainActor func sign(_ bytes: Data) async -> Data? {
        guard let context = await session.authenticateForAllow(reason: reason) else { return nil }
        defer { context.invalidate() }
        return try? session.signer(with: context)?.sign(bytes)
    }
}

/// A Deny action's request, presented as the Deny-only confirm; `since` is when the operator tapped it.
struct DenyRequest: Identifiable, Equatable {
    let payload: PushPayload
    var since = Date()
    var id: String { payload.item }
}

/// Where an approval route opens: a session's chat on a personal satellite, always as that host's
/// hosted chat (never the primary's, whose tags can collide).
struct ApprovalChatTarget: Hashable {
    let host: String
    let tag: String
    /// The focus's name when the opener knows it (the screenshot offer's destination), else the chat
    /// finds one from the Queue's rows.
    var label: String? = nil
}
