import AppKit
import Combine
import NostromoKit

/// The Fred lane's glue to the app: builds the native surface the daemon's
/// `fred_hud` pane maps to (see `DynamicFocusView.makeLeafView`), bound to the
/// daemon's retained `FredState` (already in `AppStore` after a relaunch or
/// daemon restart) and the connection state.
enum FredBindings {
    static func makeSurface(focus: Focus) -> NSView {
        let store = AppStore.shared
        let surface = FredSurfaceView(model: FredSurfaceModel(
            mailbox: store.fredMailbox,
            calendar: store.fredCalendar,
            isConnected: store.client.connected.value,
            needsYou: store.fredNeedsYou, sources: store.fredSources, slackState: store.slackState,
            archiveCapability: store.fredArchiveCapability, archivePrompt: store.fredArchivePrompt,
            archiveMessage: store.fredArchiveMessage,
            archiveRows: store.fredArchiveRows),
            detail: detailActions(store),
            slack: slackActions(store),
            // The existing manual-refresh frame with `fred: true`: the daemon wakes
            // the Fred pollers (it does not depend on Teri's store being wired).
            onRetry: { store.client.send(.refresh(source: nil, fred: true)) },
            // Retry on one source's header wakes that source only.
            onRetrySource: { kind in
                store.client.send(.refresh(source: nil, fred: true, fredSource: kind, fredReason: .retry))
            },
            // Fred coming on screen asks for a fresh calendar (the surface rate-limits this).
            onOpened: {
                store.client.send(.refresh(source: nil, fred: true, fredSource: .calendar, fredReason: .opened))
            },
            // The app's one archive store, so every window sees the same archived mail. AppKit calls this on main.
            archive: MainActor.assumeIsolated { store.fredArchive },
            archiveConsent: FredArchiveConsentActions(grant: { store.requestFredArchiveConsent() },
                                                      turnOff: { store.turnOffFredArchive() }))
        // `@Published` publishes before the property changes, so combine the
        // emitted values rather than re-reading the store.
        Publishers.CombineLatest(
            Publishers.CombineLatest4(store.$fredMailbox, store.$fredCalendar, store.client.connected,
                                      store.$fredArchiveRows),
            Publishers.CombineLatest(
                Publishers.CombineLatest4(store.$fredNeedsYou, store.$fredSources, store.$fredNeedsYouIsCurrent,
                                          store.$slackState),
                Publishers.CombineLatest3(store.$fredArchiveCapability, store.$fredArchivePrompt,
                                          store.$fredArchiveMessage)))
            .receive(on: DispatchQueue.main)
            .sink { [weak surface] base, rest in
                let (needs, consent) = rest
                surface?.model = FredSurfaceModel(mailbox: base.0, calendar: base.1, isConnected: base.2,
                                                  needsYou: needs.0, sources: needs.1, needsYouIsCurrent: needs.2,
                                                  slackState: needs.3,
                                                  archiveCapability: consent.0, archivePrompt: consent.1,
                                                  archiveMessage: consent.2, archiveRows: base.3)
            }
            .store(in: &surface.subscriptions)
        return surface
    }

    /// Slack's sign-in and sign-out verbs, and the one link the Connect sheet opens. Completions arrive on
    /// the main thread (the store handles frames there). The URL opener is the same audited path as Fred's
    /// web links.
    private static func slackActions(_ store: AppStore) -> FredSlackActions {
        FredSlackActions(
            signIn: { user, app, completion in store.slackSignIn(userToken: user, appToken: app, completion: completion) },
            signOut: { completion in store.slackSignOut(completion: completion) },
            openURL: { url in
                guard url == FredSlackConnectModel.appSettingsURL else { return }
                ActivationAudit.note("open-external-url")
                NSWorkspace.shared.open(url)
            },
            conversation: { conversation, thread, before, completion in
                store.slackConversation(conversation, threadTs: thread, before: before, completion: completion)
            },
            markRead: { conversation, thread, upTo, completion in
                store.slackMarkRead(conversation: conversation, threadTs: thread, upToTs: upTo, completion: completion)
            },
            // Open in Slack: only the shapes `FredSlackLinks` builds, re-checked here at open time.
            openSlack: { url in
                guard FredSlackLinks.isSlackDeepLink(url) else { return }
                ActivationAudit.note("open-external-url")
                NSWorkspace.shared.open(url)
            },
            // Ask Fred about this: the same daemon seed request as the mail and meeting prompts.
            seedFred: { text, completion in detailActions(store).seedFred(text, completion) })
    }

    /// Daemon-backed detail and seed requests (Unix socket only: the daemon
    /// refuses both over TCP) and the web-link opener. The bridge re-checks every
    /// URL before `NSWorkspace` sees it.
    private static func detailActions(_ store: AppStore) -> FredDetailActions {
        FredDetailBridge.actions(
            workStore: .shared,
            send: { store.client.send($0) },
            open: { ActivationAudit.note("open-external-url"); NSWorkspace.shared.open($0) })
    }
}
