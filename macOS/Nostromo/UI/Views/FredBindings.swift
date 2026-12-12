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
            needsYou: store.fredNeedsYou, sources: store.fredSources),
            detail: detailActions(store),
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
            })
        // `@Published` publishes before the property changes, so combine the
        // emitted values rather than re-reading the store.
        Publishers.CombineLatest(
            Publishers.CombineLatest3(store.$fredMailbox, store.$fredCalendar, store.client.connected),
            Publishers.CombineLatest3(store.$fredNeedsYou, store.$fredSources, store.$fredNeedsYouIsCurrent))
            .receive(on: DispatchQueue.main)
            .sink { [weak surface] base, needs in
                surface?.model = FredSurfaceModel(mailbox: base.0, calendar: base.1, isConnected: base.2,
                                                  needsYou: needs.0, sources: needs.1, needsYouIsCurrent: needs.2)
            }
            .store(in: &surface.subscriptions)
        return surface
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
