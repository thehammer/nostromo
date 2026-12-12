// Nostromo iOS — NostromoApp.swift
//
// SwiftUI app entry point. The root is a small state machine owned by `AppSession`:
//   no credential   -> Pair with Nostromo (scan, system-Camera link, or a typed code)
//   credential      -> the main tabs over a WebSocket client, hydrated from last-known content
//   notPaired       -> the no-longer-paired screen (credential and content already wiped)
// A `nostromo://pair` link goes straight to the confirmation step, in any state.

import SwiftUI
import Combine
import NostromoKit

@main
struct NostromoApp: App {

    @UIApplicationDelegateAdaptor(PushAppDelegate.self) private var pushDelegate
    @StateObject private var session = AppSession()
    @Environment(\.scenePhase) private var scenePhase

    init() {
        // Before any connection to the daemon: its `Hello` names this build (`scripts/build-identity.sh`).
        BuildIdentity.report(BuildIdentity(infoDictionary: Bundle.main.infoDictionary))
    }

    var body: some Scene {
        WindowGroup {
            RootView()
                .environmentObject(session)
                .onOpenURL { session.handle(url: $0) }
                .onChange(of: scenePhase, initial: true) { _, phase in session.scenePhaseChanged(phase) }
        }
    }
}

/// Chooses the screen for the app's phase.
struct RootView: View {
    @EnvironmentObject var session: AppSession
    @State private var pairingAgain = false
    /// What the app presents above every chat (each registered with `.appCover`): an approval card
    /// under any of them is not being read. Every chat is handed the read-only `\.appCoverUp`.
    @StateObject private var appCovers = ChatCovers()

    private var pairingLinkUp: Bool { session.phase == .paired && session.pendingLink != nil }
    private var linkErrorUp: Bool { session.linkError != nil }

    var body: some View {
        Group {
            switch session.phase {
            case .unpaired:
                PairingFlowView(session: session, link: session.pendingLink)
                    .id(session.pendingLink)
            case .noLongerPaired:
                if pairingAgain || session.pendingLink != nil {
                    PairingFlowView(session: session, link: session.pendingLink,
                                    prefillAddress: session.serverAddress)
                        .id(session.pendingLink)
                } else {
                    NoLongerPairedView(kindName: session.kindName) { pairingAgain = true }
                }
            case .paired:
                if let name = session.successName {
                    PairingSuccessView(name: name)
                } else if let store = session.store {
                    if let push = session.push {
                        PushGate(push: push, store: store) {
                            ContentView()
                                .environmentObject(store)
                                .onAppear { store.start() }
                        }
                    } else {
                        ContentView()
                            .environmentObject(store)
                            .onAppear { store.start() }
                    }
                }
            }
        }
        // A pairing link opened while already paired lands on the confirmation step.
        .fullScreenCover(isPresented: Binding(
            get: { pairingLinkUp },
            set: { if !$0 { session.pendingLink = nil } }
        )) {
            PairingFlowView(session: session, link: session.pendingLink) { session.pendingLink = nil }
        }
        .appCover(pairingLinkUp)
        .alert("Can't use that link", isPresented: Binding(
            get: { linkErrorUp },
            set: { if !$0 { session.linkError = nil } }
        )) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(session.linkError ?? "")
        }
        .appCover(linkErrorUp)
        .environment(\.appCovers, appCovers)
        .environment(\.appCoverUp, appCovers.anyUp)
    }
}

/// Holds the first screen back until the push reconcile has run (stale notifications removed, badge
/// set), or 2 s have passed, so nothing can be tapped against a notification the app is about to
/// remove. Also opens the screen for a tapped notification.
struct PushGate<Content: View>: View {
    @ObservedObject var push: PushModel
    /// The sheet is its own presentation: it does not inherit what `content` is given below, so the
    /// store is passed here and injected on the sheet explicitly.
    let store: DaemonStore
    @ViewBuilder let content: () -> Content

    var body: some View {
        content()
            .environmentObject(push)
            .allowsHitTesting(push.reconciled)
            .sheet(isPresented: Binding(
                get: { push.tapped != nil },
                set: { if !$0 { push.tapped = nil } }
            )) {
                if let payload = push.tapped {
                    PushItemView(payload: payload).environmentObject(push).environmentObject(store)
                }
            }
            .appCover(push.tapped != nil)
    }
}

/// Root content view — TabView with Sessions, Queue, Perri, Fred, and Teri tabs.
struct ContentView: View {
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession
    /// Decisions the operator closed on this phone. Over the WebSocket transport the phone answers
    /// nothing (B10, Q4), so closing only hides the sheet here.
    @State private var locallyClosedDecisions: Set<String> = []

    enum Tab: Hashable { case sessions, queue, perri, fred, teri }
    @State private var selection: Tab = .sessions
    /// The Queue tab's stack: an approval route pushes the session's chat onto it.
    @State private var queuePath = NavigationPath()
    /// The `requestId` of the decision actually on screen right now, captured
    /// at presentation time (see `.onAppear` below) — never re-derived from
    /// the live queue head. `pendingDecisions.first` can change out from
    /// under a presented sheet (e.g. a `decision_resolved` broadcast for
    /// request A arrives and removes it while A's sheet is still mid-dismiss
    /// on screen, promoting B to the head). If the swipe-to-dismiss setter
    /// below re-read the live head instead of this captured id, an operator
    /// swipe on A's sheet could fire `closeDecision` for B — a spurious
    /// Dismissed on a decision the operator never even looked at. Capturing
    /// identity at presentation time makes that race structurally
    /// impossible.
    @State private var presentedDecisionRequestId: String?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    /// The screenshot offer: hears the iOS screenshot, draws this window, and offers to send it.
    @StateObject private var offerCenter = ScreenshotOfferCenter()
    @State private var windowBox = WindowBox()

    var body: some View {
        VStack(spacing: 0) {
            ConnectionBanner()
            if let push = session.push { PushDeliveryBanner(push: push) }
            if session.approvalOpening {
                Label("Opening…", systemImage: "hourglass").font(.footnote).foregroundStyle(.secondary).padding(.vertical, 4)
            }
            // Act tier: the key-mismatch alarm, and "Sending unlocked" with Lock while a session is open.
            ActAlarmBanner(actStore: store.deviceActStore)
            SendingUnlockedBar(session: store.actSession)
            tabs
        }
        // The connection line / banner comes and goes: ease the height change instead of shoving the
        // tabs down in one frame (none at all under Reduce Motion).
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.2), value: store.connectionState)
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.2), value: store.isReconnectingQuietly)
        // Grant step 2: an open offer asks the operator (Face ID) to allow this device to send.
        .modifier(ActGrantPresenter(actStore: store.deviceActStore, kindName: session.kindName))
        // An Approval notification or link: the Queue tab, with the session's chat open when it is known.
        .onChange(of: session.approvalChat) { _, _ in deliverApprovalRoute() }
        .onChange(of: session.approvalQueueRequested) { _, _ in deliverApprovalRoute() }
        // A route held for a Face ID prompt or an Act grant opens when that ends.
        .onReceive(store.actSession.$state.receive(on: DispatchQueue.main)) { _ in deliverApprovalRoute() }
        .onReceive(store.actSession.$allowPromptUp.receive(on: DispatchQueue.main)) { _ in deliverApprovalRoute() }
        .onReceive(store.deviceActStore.$pendingOffer.receive(on: DispatchQueue.main)) { _ in deliverApprovalRoute() }
        .onChange(of: session.pendingLink) { _, _ in deliverApprovalRoute() }
        // Settings lives on the Sessions tab.
        .onChange(of: session.connectionSettingsRequested) { _, requested in if requested { selection = .sessions } }
        .alert(SecurityCopy.securingDidNotFinish, isPresented: Binding(
            get: { session.securingNotice != nil },
            set: { if !$0 { session.securingNotice = nil } }
        )) {
            Button("OK", role: .cancel) {}
        }
        .appCover(session.securingNotice != nil)
        .modifier(ScreenshotOfferPresenter(center: offerCenter, offers: offerCenter.offers, windowBox: windowBox, selection: selection,
                                           promptUp: { screenshotPromptUp }, openChat: openSessionChat))
        .onChange(of: scenePhase) { _, phase in if phase == .background { offerCenter.appBackgrounded() } }
    }

    /// A prompt the screen must not be photographed under: Face ID, a grant, the pairing confirmation, or
    /// a decision or notification sheet.
    private var screenshotPromptUp: Bool {
        ScreenCaptureEligibility.promptUp(
            unlocking: store.actSession.state == .unlocking, faceIDPromptUp: store.actSession.allowPromptUp,
            grantOffered: store.deviceActStore.actionableOffer != nil, pairingConfirmation: session.pendingLink != nil,
            decisionSheet: decisionSheetUp, pushItemTapped: session.push?.tapped != nil)
    }

    /// Face ID in progress, an Act grant on offer, or a pairing confirmation: never dismissed by a route.
    private var criticalPromptActive: Bool {
        ApprovalRoute.Delivery.criticalPromptActive(
            unlocking: store.actSession.state == .unlocking, grantOffered: store.deviceActStore.actionableOffer != nil,
            pairingConfirmation: session.pendingLink != nil, allowFaceIDUp: store.actSession.allowPromptUp)
    }

    /// The decision the sheet presents: the first one not closed on this phone.
    private var presentedDecision: PendingDecision? {
        store.pendingDecisions.first { !locallyClosedDecisions.contains($0.requestId) }
    }

    private var decisionSheetUp: Bool {
        store.pendingDecisions.contains { !locallyClosedDecisions.contains($0.requestId) }
    }

    /// Opens a waiting approval route: held while a critical prompt is up; otherwise the app's own
    /// non-critical sheets (decision, item, settings) close first so the chat is not pushed out of sight.
    private func deliverApprovalRoute() {
        guard session.approvalChat != nil || session.approvalQueueRequested else { return }
        let sheetUp = decisionSheetUp || session.push?.tapped != nil
        switch ApprovalRoute.Delivery.delivery(criticalPromptActive: criticalPromptActive,
                                               otherSheetUp: sheetUp) {
        case .hold:
            return
        case .dismissSheetsFirst, .now:
            locallyClosedDecisions.formUnion(store.pendingDecisions.map(\.requestId))
            session.push?.tapped = nil
            session.dismissSheetsTick += 1
        }
        // Resolved again against the store as it is now; a route held past its lifetime does nothing.
        guard let route = session.takeApprovalRoute() else { return }
        switch route {
        case .chat(let host, let tag):
            openSessionChat(host: host, tag: tag, label: nil)
        case .queue:
            selection = .queue
            queuePath = NavigationPath()
        case .unavailable:
            break
        }
    }

    /// The Queue tab with `tag`'s chat on `host` pushed onto it (what an approval route does).
    private func openSessionChat(host: String, tag: String, label: String?) {
        selection = .queue
        queuePath = NavigationPath([ApprovalChatTarget(host: host, tag: tag, label: label)])
    }

    private var tabs: some View {
        TabView(selection: $selection) {
            SessionsTab()
                .tag(Tab.sessions)
                .tabItem { Label("Sessions", systemImage: "list.bullet.rectangle") }

            QueueTab(path: $queuePath)
                .tag(Tab.queue)
                .tabItem { Label("Queue", systemImage: "tray.full") }
                .badge(TabBadges.queue(rows: store.mergedQueue(primaryName: HostNames.primary)))

            PerriTab()
                .tag(Tab.perri)
                .tabItem { Label("Perri", systemImage: "checkmark.seal") }
                .badge(TabBadges.perri(
                    primaryQueue: store.showsPrimary(primaryName: HostNames.primary) ? store.perriQueue : nil,
                    sections: store.perriSections(primaryName: HostNames.primary)))

            FredTab()
                .tag(Tab.fred)
                .tabItem { Label("Fred", systemImage: "envelope") }

            TeriTab()
                .tag(Tab.teri)
                .tabItem { Label("Teri", systemImage: "checklist") }
        }
        // Decision modals present above the root TabView (ios-curated-view-
        // parity W3, D1) — never from a region/focus view — so a decision
        // arriving while the operator is on, say, the Fred tab leaves them
        // on the Fred tab, and this surface is never inside a lazy
        // container (the recycle-and-re-arm shape that forced
        // TurnInteractionStore into existence on macOS for AskQuestionView).
        .sheet(item: Binding<PendingDecision?>(
            get: { presentedDecision },
            set: { newValue in
                // SwiftUI calls this setter when the PRESENTATION wants to
                // write the binding back to nil — i.e. the operator swiped
                // the sheet away without tapping a choice or Dismiss. It is
                // NOT called when `pendingDecisions` changes for some other
                // reason (a tap-driven answer, or DaemonStore removing an
                // entry the daemon reported resolved elsewhere) — those
                // dismiss the sheet by changing the `get` side, with no
                // wire traffic from here. That asymmetry is what makes a
                // system-initiated close send nothing (D5): only a genuine
                // operator swipe ever reaches this closure.
                //
                // Deliberately targets `presentedDecisionRequestId`, NOT
                // `store.pendingDecisions.first` read fresh here — the live
                // queue head can have already moved on to a different
                // request by the time this fires (see the property's doc
                // comment), and answering the wrong request is exactly the
                // failure this surface exists to prevent.
                if newValue == nil, let requestId = presentedDecisionRequestId {
                    closeDecision(.operatorDismissed, for: requestId)
                }
            }
        )) { request in
            DecisionSheetView(
                request: request,
                askingFocusName: store.focuses[request.tag]?.displayName,
                resolution: store.decisionStore.resolution(for: request.requestId),
                readOnly: readOnlyDecisions,
                onClose: { reason in
                    switch reason {
                    case .operatorChose(let choiceId):
                        closeDecision(.operatorChose(choiceId), for: request.requestId)
                    case .operatorDismissed:
                        closeDecision(.operatorDismissed, for: request.requestId)
                    case .supersededByDaemon:
                        // No code path in DecisionSheetView constructs this
                        // case (see its doc comment) — kept here only so
                        // the switch stays exhaustive if that ever changes.
                        break
                    }
                }
            )
            // Captures which request is actually on screen, at the moment
            // it's presented — see `presentedDecisionRequestId`'s doc
            // comment. `request` here is the value SwiftUI already
            // committed to presenting, not a live re-read, so this is safe
            // even if `pendingDecisions` mutates immediately afterward.
            .onAppear { presentedDecisionRequestId = request.requestId }
        }
        .appCover(presentedDecision != nil)
    }

    /// The one place `DecisionStore.claimAnswer` and `DaemonStore.answerDecision`
    /// are called from — claiming before sending is what makes a second,
    /// contradictory answer for the same request structurally impossible on
    /// this client. `.supersededByDaemon` never reaches here (see
    /// `DecisionCloseReason`'s doc comment): a system-initiated close is
    /// realized by `DaemonStore` removing the request from
    /// `pendingDecisions` directly, which dismisses this sheet with no call
    /// through this function at all.
    private func closeDecision(_ reason: DecisionCloseReason, for requestId: String) {
        // The phone answers a decision only on the legacy transport, never over the WebSocket one
        // (it answers only through the five signed Act verbs, never approvals): "Answer it on your Mac".
        if readOnlyDecisions {
            locallyClosedDecisions.insert(requestId)
            return
        }
        let choiceId: String?
        switch reason {
        case .operatorChose(let id): choiceId = id
        case .operatorDismissed:     choiceId = nil
        case .supersededByDaemon:    return
        }

        let record: DecisionResolutionRecord = choiceId.map { .choice($0) } ?? .dismissed
        if store.decisionStore.claimAnswer(requestId: requestId, record: record) {
            store.answerDecision(requestId: requestId, choiceId: choiceId)
        }
    }

    private var readOnlyDecisions: Bool { !store.canMutate }
}

// MARK: - Screenshot offer

/// The screenshot offer's three parts around the app's tabs: the banner (over the content, under every
/// sheet), the sheet that opens on Choose…, and the watcher that puts the picture in the chosen chat's
/// tray. Owns no rule: the Kit's `ScreenCaptureEligibility` decides, the center asks it.
private struct ScreenshotOfferPresenter: ViewModifier {
    @EnvironmentObject var store: DaemonStore
    let center: ScreenshotOfferCenter
    @ObservedObject var offers: ScreenshotOfferStore
    let windowBox: WindowBox
    let selection: ContentView.Tab
    let promptUp: () -> Bool
    let openChat: (_ host: String, _ tag: String, _ label: String?) -> Void

    /// The banner (an offer, or the word about a picture that could not be added) is drawn over the
    /// top of the app: a chat's approval card under it is not being read.
    private var bannerUp: Bool { offers.bannerUp }

    func body(content: Content) -> some View {
        content
            .environment(\.visibleScreens, center.screens)
            .background(WindowProbe(box: windowBox))
            .overlay(alignment: .top) {
                if bannerUp {
                    ScreenshotOfferBanner(offers: offers)
                        .transition(.move(edge: .top).combined(with: .opacity))
                }
            }
            .animation(.easeInOut(duration: 0.2), value: bannerUp)
            .appCover(bannerUp)
            .background(ScreenshotOfferSheetHost(offers: offers, openChat: openChat))
            .background(ScreenshotHandoffWatcher(offers: offers))
            .onAppear {
                center.window = { windowBox.window }
                bindRules()
            }
            // The rules read the tab as it was when last bound: keep it current.
            .onChange(of: selection) { _, _ in bindRules() }
    }

    private func bindRules() {
        let tab = selection
        center.rules = {
            ScreenshotOfferCenter.Rules(
                hostEgress: store.screenshotHostEgress(primaryName: HostNames.primary),
                actAvailable: store.screenshotActAvailable(primaryName: HostNames.primary),
                // The Fred and Teri tabs are never offered, whatever their views reported.
                promptUp: promptUp() || tab == .fred || tab == .teri)
        }
    }
}

/// Presents the choose sheet while the offer is choosing. Its own view so it observes the offer.
private struct ScreenshotOfferSheetHost: View {
    @ObservedObject var offers: ScreenshotOfferStore
    @EnvironmentObject var store: DaemonStore
    let openChat: (_ host: String, _ tag: String, _ label: String?) -> Void

    var body: some View {
        Color.clear
            .sheet(isPresented: Binding(
                get: { offers.offer.isChoosing },
                // Continue also closes the sheet: only a sheet still choosing is a dismissal.
                set: { if !$0, offers.offer.isChoosing { offers.dismiss() } }
            )) {
                if let picture = offers.offer.picture {
                    let list = store.sendDestinations(primaryName: HostNames.primary)
                    SendScreenSheet(
                        picture: picture, destinations: list,
                        preselected: SendDestinations.defaultDestination(
                            in: list, lastSent: store.lastSentTarget, openChat: store.openChatTarget),
                        onContinue: { destination in
                            offers.continueInChat(destination.target)
                            openChat(destination.host, destination.tag, destination.label)
                        },
                        onCancel: { offers.dismiss() })
                }
            }
            .appCover(offers.offer.isChoosing)
    }
}

/// While a picture waits for the chat he chose, puts it in that chat's tray as soon as the chat can take
/// it (a chat just opened has not heard its host yet). Attaching never sends.
private struct ScreenshotHandoffWatcher: View {
    @ObservedObject var offers: ScreenshotOfferStore
    @EnvironmentObject var store: DaemonStore

    var body: some View {
        Color.clear.task(id: offers.pendingTarget) { @MainActor in
            guard let target = offers.pendingTarget else { return }
            while !Task.isCancelled, offers.pendingTarget == target {
                if store.openChatTarget == target {
                    let actions = store.hostedChatActions(host: target.host, tag: target.tag)
                    if offers.deliver(availability: actions.attachAvailability, attach: { actions.attach($0) }) { return }
                }
                try? await Task.sleep(for: .milliseconds(150))
            }
        }
    }
}

// MARK: - SessionsTab

private struct SessionsTab: View {
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession
    @State private var showSettings = false

    var body: some View {
        NavigationStack {
            FocusListView()
                .navigationTitle("Nostromo")
                .toolbar {
                    ToolbarItem(placement: .navigationBarTrailing) {
                        Button {
                            showSettings = true
                        } label: {
                            Image(systemName: "gearshape")
                        }
                    }
                }
        }
        .onChange(of: session.dismissSheetsTick) { _, _ in showSettings = false }
        // A connection banner's Settings button (secure this device, or the server key changed).
        .onChange(of: session.connectionSettingsRequested) { _, requested in
            if requested { showSettings = true; session.connectionSettingsRequested = false }
        }
        .sheet(isPresented: $showSettings) {
            DeviceSettingsView()
                .environmentObject(session)
        }
        .appCover(showSettings)
    }
}

// MARK: - QueueTab

private struct QueueTab: View {
    @EnvironmentObject var store: DaemonStore
    @Binding var path: NavigationPath

    var body: some View {
        NavigationStack(path: $path) {
            MotherQueueView()
                .navigationTitle("Queue")
                .navigationDestination(for: ApprovalChatTarget.self) { target in
                    chat(target)
                }
        }
    }

    /// The same chat the Queue's "Needs you" row opens, so it attaches with `approval_cards` and shows
    /// the card (or the stall wording) exactly as when opened by hand.
    @ViewBuilder private func chat(_ target: ApprovalChatTarget) -> some View {
        let label = store.mergedQueue(primaryName: HostNames.primary)
            .first { $0.kind == .approval && $0.host == target.host && $0.tag == target.tag }?.text
            ?? target.label ?? target.tag
        HostedChatView(host: target.host, tag: target.tag, label: label)
    }
}

// MARK: - PerriTab

private struct PerriTab: View {
    var body: some View {
        NavigationStack {
            PerriView()
                .navigationTitle("Perri")
        }
    }
}

// MARK: - FredTab

private struct FredTab: View {
    var body: some View {
        NavigationStack {
            FredView()
                .navigationTitle("Fred")
        }
    }
}

// MARK: - TeriTab

private struct TeriTab: View {
    var body: some View {
        NavigationStack {
            TeriView()
                .navigationTitle("Teri")
        }
    }
}
