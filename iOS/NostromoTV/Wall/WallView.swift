// The summary wall (dark, full screen): the summary band, one column per host, the Mother band. Views are thin
// over `TvWallModel`; this one owns the clock (a once-a-second timeline), the poller's start and stop with the
// app's scene phase, keep-awake and the burn-in drift. Nothing is written to disk.

import NostromoKit
import SwiftUI

/// Resolves the paired connection, then shows the wall.
struct WallRoot: View {
    @ObservedObject var session: TvPairedSession
    let primaryName: String

    var body: some View {
        if let connection = session.wallConnection() {
            WallView(session: session, primaryName: primaryName, connection: connection)
        } else {
            // A credential the wall cannot use (no pinned key): start again from pairing.
            NotPairedView { Task { await session.unpair() } }
        }
    }
}

struct WallView: View {
    @ObservedObject var session: TvPairedSession
    let primaryName: String
    @StateObject private var store: TvWallStore
    @Environment(\.scenePhase) private var scenePhase
    @AppStorage(TvKeepAwakeSetting.key) private var keepAwake = true

    init(session: TvPairedSession, primaryName: String, connection: (server: TvServer, bearer: String, pin: ServerPin)) {
        self.session = session
        self.primaryName = primaryName
        _store = StateObject(wrappedValue: TvWallStore(
            primaryName: primaryName, client: TvHttpClient(), server: connection.server, bearer: connection.bearer,
            pin: connection.pin, session: session))
    }

    var body: some View {
        NavigationStack {
            TimelineView(.periodic(from: .now, by: 1)) { context in
                let screen = store.model.screen(at: context.date)
                let drift = TvWallDrift.offset(at: context.date)
                ZStack {
                    TvTheme.background.ignoresSafeArea()
                    if screen.isDimmed, let text = screen.dimmedText {
                        Text(text)
                            .font(TvTheme.font(TvWallMetrics.summarySecondarySize, .semibold))
                            .foregroundStyle(TvTheme.textDim)
                    } else {
                        content(screen)
                    }
                }
                .offset(x: drift.x, y: drift.y)
                .animation(.easeInOut(duration: 30), value: drift)
                .animation(.easeInOut(duration: 2), value: screen.isDimmed)
            }
        }
        .onChange(of: scenePhase, initial: true) { _, phase in applyPhase(phase) }
        .onChange(of: keepAwake) { _, _ in applyPhase(scenePhase) }
        .onDisappear {
            store.stop()
            KeepAwake.apply(settingOn: keepAwake, inFront: false)
        }
    }

    private func content(_ screen: TvWallScreen) -> some View {
        VStack(alignment: .leading, spacing: 32) {
            SummaryBand(screen: screen)
            GeometryReader { proxy in
                let capacity = HostColumn.capacity(forHeight: proxy.size.height)
                HStack(alignment: .top, spacing: 32) {
                    ForEach(screen.hosts) { HostColumn(host: $0, capacity: capacity) }
                }
            }
            HStack(alignment: .bottom) {
                if let mother = screen.mother { MotherBand(mother: mother) }
                Spacer(minLength: 0)
                NavigationLink("Settings") { TvSettingsView(session: session, primaryName: primaryName) }
                    .font(TvTheme.font(TvWallMetrics.fineSize))
            }
        }
        .padding(.horizontal, 80)
        .padding(.vertical, 60)
    }

    /// In front: poll, and keep the TV awake if the setting is on. Anywhere else: neither.
    private func applyPhase(_ phase: ScenePhase) {
        let inFront = phase == .active
        if inFront { store.start() } else { store.stop() }
        KeepAwake.apply(settingOn: keepAwake, inFront: inFront)
    }
}
