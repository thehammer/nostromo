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
                .onChange(of: scenePhase, initial: true) { _, phase in
                    session.scenePhaseChanged(phase)
                    DiagController.shared.scenePhaseChanged(phase)
                }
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

/// Root content view — TabView with Sessions, Jobs, Changes, Reviews, and Tasks tabs.
struct ContentView: View {
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession
    /// Something the app presents (a sheet, a review being read, a confirmation) is up: the automatic
    /// refresh after a gap waits for it.
    @Environment(\.appCoverUp) private var appCoverUp
    /// Decisions the operator closed on this phone: closing hides the card here and sends nothing.
    @State private var locallyClosedDecisions: Set<String> = []

    enum Tab: Hashable { case sessions, queue, changes, perri, teri }
    @State private var selection: Tab = .sessions
    /// The Sessions tab's stack: an approval route pushes the session's chat onto it (`apply`).
    @State private var sessionsPath = NavigationPath()
    /// The Queue tab's stack (Mother jobs): only ever popped to its root.
    @State private var queuePath = NavigationPath()
    /// What each tab's badge counts, by home (`TabBadges`): Queue (Mother and generic items), Sessions
    /// (decisions and approvals), Perri (reviews). Together they are the app icon's badge.
    @State private var waitingCount = 0
    @State private var waitingItems: [PushWaitingItemWire] = []
    @State private var sessionsCount = 0
    @State private var reviewCount = 0
    /// The first home with something waiting, in the order Sessions, Queue, Perri: where the banner and the
    /// waiting-list notification go.
    @State private var firstHome: TabBadges.Home?
    /// The decision actually on screen right now, captured at presentation time (see `.onAppear` below),
    /// never re-derived from the live queue head. `pendingDecisions.first` can change out from under a
    /// presented sheet (a `decision_resolved` for request A removes it while A's sheet is on screen,
    /// promoting B to the head); the card must stay A, with its resolved line, until the operator closes it.
    @State private var latchedDecision: DecisionRef?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    /// The screenshot offer: hears the iOS screenshot, draws this window, and offers to send it.
    @StateObject private var offerCenter = ScreenshotOfferCenter()
    @State private var windowBox = WindowBox()

    var body: some View {
        let _ = DiagProbe.render(.rootTabs)
        VStack(spacing: 0) {
            ConnectionBanner()
            if let push = session.push { PushDeliveryBanner(push: push) }
            if let home = firstHome, selection != tab(for: home) {
                WaitingBanner(count: waitingCount + sessionsCount + reviewCount,
                              destinationName: tabName(for: home)) { apply(TabRoute.banner(home: home)) }
            }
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
        // An Approval notification or link: the Sessions tab, with the session's chat pushed when it is known.
        .onChange(of: session.approvalChat) { _, _ in deliverApprovalRoute() }
        .onChange(of: session.approvalQueueRequested) { _, _ in deliverApprovalRoute() }
        // A route (or a Deny) held for a Face ID prompt or an Act grant opens when that ends.
        .onReceive(store.actSession.$state.receive(on: DispatchQueue.main)) { _ in deliverPending() }
        .onReceive(store.actSession.$allowPromptUp.receive(on: DispatchQueue.main)) { _ in deliverPending() }
        .onReceive(store.deviceActStore.$pendingOffer.receive(on: DispatchQueue.main)) { _ in deliverPending() }
        .onChange(of: session.pendingLink) { _, _ in deliverPending() }
        // A notification's Deny action: shown by `deliverDeny` under the same rules, one at a time.
        .onChange(of: session.denyPending) { _, _ in deliverDeny() }
        .onChange(of: decisionSheetUp) { _, _ in deliverDeny() }
        .onChange(of: session.push?.tapped) { _, _ in deliverDeny() }
        // Waiting on you: the same count as the app icon's badge, and the list a notification can ask for.
        .onReceive(session.push?.$waiting.eraseToAnyPublisher() ?? Just([]).eraseToAnyPublisher()) { items in
            waitingItems = items
            waitingCount = TabBadges.queue(waiting: items)
            sessionsCount = TabBadges.sessions(waiting: items)
            reviewCount = TabBadges.perri(waiting: items)
            firstHome = TabBadges.firstHome(waiting: items)
        }
        .onChange(of: session.waitingListTick) { _, _ in
            session.push?.tapped = nil
            session.dismissSheetsTick += 1
            apply(TabRoute.waitingList(firstHome: firstHome))
        }
        // A row of the Queue tab about one of Perri's decisions.
        .onChange(of: session.perriDecisionRequested) { _, asked in
            if let asked, let host = asked.host { apply(.perriDecision(host: host, id: asked.requestId)) }
        }
        .modifier(PerriDecisionHaptics(answers: store.perriAnswerStore))
        .modifier(PerriAutoHaptics(auto: store.perriAutoStore))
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
        .onAppear { DiagController.shared.link(to: store) }
        .onChange(of: store.connected) { _, _ in DiagController.shared.refreshLink() }
        .onChange(of: appCoverUp, initial: true) { _, up in store.holdAutoRefresh("app-cover", up) }
        .onChange(of: scenePhase) { _, phase in
            if phase == .background { offerCenter.appBackgrounded() }
            deliverDeny()
        }
    }

    /// A prompt the screen must not be photographed under: Face ID, a grant, the pairing confirmation, or
    /// a decision or notification sheet.
    private var screenshotPromptUp: Bool {
        ScreenCaptureEligibility.promptUp(
            unlocking: store.actSession.state == .unlocking, faceIDPromptUp: store.actSession.allowPromptUp,
            grantOffered: store.deviceActStore.actionableOffer != nil, pairingConfirmation: session.pendingLink != nil,
            decisionSheet: decisionSheetUp, pushItemTapped: session.push?.tapped != nil,
            denySheet: session.denyRequest != nil)
    }

    /// Face ID in progress, an Act grant on offer, or a pairing confirmation: never dismissed by a route.
    private var criticalPromptActive: Bool {
        ApprovalRoute.Delivery.criticalPromptActive(
            unlocking: store.actSession.state == .unlocking, grantOffered: store.deviceActStore.actionableOffer != nil,
            pairingConfirmation: session.pendingLink != nil, allowFaceIDUp: store.actSession.allowPromptUp)
    }

    /// The decision the sheet presents: the card on screen (until it is closed or gone), else one asked for
    /// by `openDecision`, else the first of the primary's own not closed on this phone.
    private var presentedDecision: DecisionRef? {
        func open(_ ref: DecisionRef) -> Bool {
            !locallyClosedDecisions.contains(ref.requestId)
                && store.decisionCard(host: ref.host, requestId: ref.requestId) != nil
        }
        if let latched = latchedDecision, open(latched) { return latched }
        if let asked = session.decisionRequested, open(asked) { return asked }
        return store.pendingDecisions.first { !locallyClosedDecisions.contains($0.requestId) }
            .map { DecisionRef(host: nil, requestId: $0.requestId) }
    }

    private var decisionSheetUp: Bool {
        store.pendingDecisions.contains { !locallyClosedDecisions.contains($0.requestId) } || presentedDecision != nil
    }

    /// Over the WebSocket transport an answer is signed (`DecisionActions`); only the legacy transport answers unsigned.
    private var readOnlyDecisions: Bool { !store.canMutate }

    private func deliverPending() {
        deliverApprovalRoute()
        deliverDeny()
    }

    /// Puts a waiting Deny-only confirm on screen under the delivery rules (`DenyDelivery`): held while a Face ID
    /// prompt, a grant or a pairing confirmation is up or the app is not in front; the app's other sheets
    /// close first (and the check runs again once they are gone); dropped when it waited past its lifetime,
    /// so it never lists a later state than the tap. Nothing here signs anything.
    private func deliverDeny() {
        guard let pending = session.denyPending else { return }
        switch DenyDelivery.decide(since: pending.since, now: Date(), appActive: scenePhase == .active,
                                   criticalPromptActive: criticalPromptActive,
                                   otherSheetUp: decisionSheetUp || session.push?.tapped != nil) {
        case .expired:
            session.denyPending = nil
        case .hold:
            return
        case .dismissSheetsFirst:
            locallyClosedDecisions.formUnion(store.pendingDecisions.map(\.requestId))
            session.push?.tapped = nil
            session.dismissSheetsTick += 1
            // The sheets take a moment to leave; look again after.
            Task { @MainActor in
                try? await Task.sleep(nanoseconds: 600_000_000)
                deliverDeny()
            }
        case .present:
            session.denyPending = nil
            session.denyRequest = pending
        }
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
        if let tabRoute = TabRoute.approval(route) { apply(tabRoute) }
    }

    /// The Sessions tab with `tag`'s chat on `host` pushed onto its own stack (the screenshot offer's Continue).
    private func openSessionChat(host: String, tag: String, label: String?) {
        apply(TabRoute.sendScreenChat(host: host, tag: tag), label: label)
    }

    /// A Changes row's owner: that session's chat, on its own Mac, pushed onto the Sessions stack.
    private func openChangesOwner(_ target: ChangesOwnerTarget) {
        selection = .sessions
        sessionsPath = NavigationPath([FocusScreenSelection(host: target.host, tag: target.tag, label: target.name)])
    }

    /// The only writer of `selection` from a route, and of either tab path. A session's chat goes only onto the
    /// Sessions stack; Queue and Perri are shown at their root, Perri scrolled to a decision when one is asked for.
    private func apply(_ route: TabRoute, label: String? = nil) {
        selection = tab(for: route.tab)
        switch route {
        case .root(.sessions): sessionsPath = NavigationPath()
        case .root(.queue): queuePath = NavigationPath()
        case .root(.perri): break
        case .sessionChat(let host, let tag):
            sessionsPath = NavigationPath([ApprovalChatTarget(host: host, tag: tag, label: label)])
        case .perriDecision(let host, let id):
            session.perriDecisionRequested = DecisionRef(host: host, requestId: id)
        }
    }

    private func tab(for home: TabBadges.Home) -> Tab {
        switch home {
        case .sessions: return .sessions
        case .queue: return .queue
        case .perri: return .perri
        }
    }

    private func tabName(for home: TabBadges.Home) -> String {
        switch home {
        case .sessions: return "Sessions"
        case .queue: return "Jobs"
        case .perri: return "Reviews"
        }
    }

    /// The Queue tab's badge: its push items, and each of Perri's decisions this phone can post an answer to.
    /// Those are no push items, so the app icon and the banner do not count them.
    private var queueBadge: Int {
        TabBadges.queue(waiting: waitingItems, rows: store.perriDecisionRows(primaryName: HostNames.primary))
    }

    /// The Perri tab's badge. With a push model it is the `.review` items, so the three badges sum to the
    /// app icon's; without one, the pull requests in Needs you, once each however many Macs list them.
    private var perriBadge: Int {
        if session.push != nil { return reviewCount }
        return TabBadges.perri(
            primaryQueue: store.showsPrimary(primaryName: HostNames.primary) ? store.perriQueue : nil,
            sections: store.perriSections(primaryName: HostNames.primary))
    }

    private var tabs: some View {
        TabView(selection: $selection) {
            SessionsTab(path: $sessionsPath)
                .tag(Tab.sessions)
                .tabItem {
                    Label("Sessions", systemImage: "list.bullet.rectangle")
                        .accessibilityLabel(TabBadges.sessionsLabel(count: sessionsCount))
                        .help(TabBadges.sessionsLabel(count: sessionsCount))
                }
                .badge(sessionsCount)

            QueueTab(path: $queuePath)
                .tag(Tab.queue)
                .tabItem {
                    Label("Jobs", systemImage: "tray.full")
                        .accessibilityLabel(TabBadges.queueLabel(count: queueBadge))
                        .help(TabBadges.queueLabel(count: queueBadge))
                }
                .badge(queueBadge)

            // No badge: an open PR is not something waiting on the operator's phone.
            ChangesTab(openOwner: openChangesOwner)
                .tag(Tab.changes)
                .tabItem { Label("Changes", systemImage: "arrow.triangle.pull") }

            PerriTab()
                .tag(Tab.perri)
                .tabItem {
                    Label("Reviews", systemImage: "checkmark.seal")
                        .accessibilityLabel(TabBadges.perriLabel(count: perriBadge))
                        .help(TabBadges.perriLabel(count: perriBadge))
                }
                .badge(perriBadge)

            TeriTab()
                .tag(Tab.teri)
                .tabItem { Label("Tasks", systemImage: "checklist") }
        }
        // The Macs check GitHub while the Changes tab is on screen. A chat opened from it is on Sessions.
        .onChange(of: selection, initial: true) { _, tab in store.changesTabShown(tab == .changes) }
        // Decision modals present above the root TabView (ios-curated-view-
        // parity W3, D1) — never from a region/focus view — so a decision
        // arriving while the operator is on, say, the Tasks tab leaves them
        // on the Tasks tab, and this surface is never inside a lazy
        // container (the recycle-and-re-arm shape that forced
        // TurnInteractionStore into existence on macOS for AskQuestionView).
        .sheet(item: Binding<DecisionRef?>(
            get: { presentedDecision },
            set: { newValue in
                // The PRESENTATION writes nil back when the operator swipes the sheet away. That only
                // hides the card on this phone: an answer is sent by Send after its confirm line and Face
                // ID, never by closing. A change in `pendingDecisions` or in how the request ended moves
                // the `get` side and sends nothing.
                if newValue == nil, let presented = presentedDecision { closeDecisionSheet(presented) }
            }
        )) { ref in
            DecisionSheetView(
                ref: ref,
                actions: store.decisionActions,
                legacyAnswer: readOnlyDecisions ? nil : { selection in answerOnLegacy(selection, for: ref) },
                onClose: { closeDecisionSheet(ref) }
            )
            // Latches the card on screen at presentation: it stays up with its resolved line after the
            // request leaves the queue, and the queue head moving on cannot swap it for another request.
            .onAppear { latchedDecision = ref }
        }
        // An approval notification's Deny action: the Deny-only confirm. Nothing is signed until its button.
        .sheet(item: $session.denyRequest) { request in
            DenyConfirmView(payload: request.payload).environmentObject(session).environmentObject(store)
        }
        // The Deny sheet shows approval commands and covers whatever is under it, a chat with a live approval card
        // included: that card's read-to-the-end gate must not keep counting beneath it.
        .appCover(session.denyRequest != nil)
        .onChange(of: session.decisionRequested) { _, asked in
            // `openDecision`: show it even if it was closed here before.
            guard let asked else { return }
            locallyClosedDecisions.remove(asked.requestId)
            latchedDecision = nil
        }
        .appCover(presentedDecision != nil)
    }

    /// Hides the card on this phone. Sends nothing: no answer is ever a side effect of closing.
    private func closeDecisionSheet(_ ref: DecisionRef) {
        locallyClosedDecisions.insert(ref.requestId)
        if latchedDecision == ref { latchedDecision = nil }
        if session.decisionRequested == ref { session.decisionRequested = nil }
    }

    /// The legacy transport's unsigned answer: the one place `DecisionStore.claimAnswer` and
    /// `DaemonStore.answerDecision` are called from. Claiming before sending is what makes a second,
    /// contradictory answer for the same request structurally impossible on this client. The WebSocket
    /// transport never comes here: its answers are signed, by `DecisionActions`, after Face ID.
    private func answerOnLegacy(_ selection: DecisionSelection, for ref: DecisionRef) {
        let choiceId: String?
        switch selection {
        case .choice(let id): choiceId = id
        case .dismiss:        choiceId = nil
        }
        let record: DecisionResolutionRecord = choiceId.map { .choice($0) } ?? .dismissed
        if store.decisionStore.claimAnswer(requestId: ref.requestId, record: record) {
            store.answerDecision(requestId: ref.requestId, choiceId: choiceId)
        }
    }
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
                offers.refreshLists = { [store] in store.refreshSessionListsNow() }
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
                // The Tasks tab is never offered, whatever their views reported.
                promptUp: promptUp() || tab == .teri,
                openChat: store.openChatTarget)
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
                    SendScreenSheet(
                        picture: picture, shownChat: offers.shownChat,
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
    @Binding var path: NavigationPath
    @State private var showSettings = false

    var body: some View {
        NavigationStack(path: $path) {
            FocusListView(openFocus: { path.append($0) })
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
                .navigationDestination(for: ApprovalChatTarget.self) { target in
                    chat(target)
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

    /// The same chat the Sessions row opens, so it attaches with `approval_cards` and shows
    /// the card (or the stall wording) exactly as when opened by hand.
    @ViewBuilder private func chat(_ target: ApprovalChatTarget) -> some View {
        let label = store.mergedQueue(primaryName: HostNames.primary)
            .first { $0.kind == .approval && $0.host == target.host && $0.tag == target.tag }?.text
            ?? target.label ?? target.tag
        HostedChatView(host: target.host, tag: target.tag, label: label)
    }
}

// MARK: - QueueTab

private struct QueueTab: View {
    @Binding var path: NavigationPath

    var body: some View {
        NavigationStack(path: $path) {
            MotherQueueView()
                .navigationTitle("Jobs")
        }
    }
}

// MARK: - ChangesTab

private struct ChangesTab: View {
    let openOwner: (ChangesOwnerTarget) -> Void

    var body: some View {
        NavigationStack {
            ChangesView(openOwner: openOwner)
                .navigationTitle("Changes")
        }
    }
}

// MARK: - PerriTab

private struct PerriTab: View {
    var body: some View {
        NavigationStack {
            PerriView()
                .navigationTitle("Reviews")
        }
    }
}

// MARK: - TeriTab

private struct TeriTab: View {
    var body: some View {
        NavigationStack {
            TeriView()
                .navigationTitle("Tasks")
        }
    }
}
