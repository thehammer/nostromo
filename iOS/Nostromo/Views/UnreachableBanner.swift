// Nostromo iOS — UnreachableBanner.swift
//
// The connection line over last-known content (PRD-AC22): a quiet "Connecting… showing <time>"
// while the app tries again, the orange banner with its age line and Try now when the server cannot
// be reached, and the Local Network banner (D1). What to draw is decided by `ConnectionNotice`.
// None of them ever moves the app to the pairing screen.

import SwiftUI
import NostromoKit

struct ConnectionBanner: View {
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession

    var body: some View {
        let notice = ConnectionNotice.line(
            state: store.connectionState, quiet: store.isReconnectingQuietly, isStale: store.isStale,
            lastKnownAt: store.lastKnownAt, now: Date(), calendar: .current, locale: .current,
            unreachableBanner: PairingCopy.unreachableBanner(address: session.serverAddress))
        switch notice {
        case .none:
            EmptyView()
        case .connecting(let text):
            Text(text)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.bar)
        case .unreachable(let text, let age):
            banner(text, age: age, settings: false)
        case .localNetworkDenied:
            banner(PairingCopy.localNetworkBanner(address: session.serverAddress), age: nil, settings: true)
        }
    }

    private func banner(_ text: String, age: String?, settings: Bool) -> some View {
        // At accessibility text sizes the button drops under the text instead of squeezing it.
        ViewThatFits(in: .horizontal) {
            bannerRow(text, age: age, settings: settings, vertical: false)
            bannerRow(text, age: age, settings: settings, vertical: true)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.orange.opacity(0.2))
    }

    private func bannerRow(_ text: String, age: String?, settings: Bool, vertical: Bool) -> some View {
        let layout = vertical ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6))
                              : AnyLayout(HStackLayout(spacing: 8))
        return layout {
            HStack(spacing: 8) {
                // Decorative: the text says it; the icon is not a separate VoiceOver stop.
                Image(systemName: "wifi.slash").accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(text).font(.footnote)
                    if let age { Text(age).font(.footnote).foregroundStyle(.secondary) }
                }
                .accessibilityElement(children: .combine)
            }
            if !vertical { Spacer(minLength: 4) }
            if settings {
                Button("Settings") {
                    if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                }
                .font(.footnote.weight(.semibold))
            } else {
                Button(ConnectionNotice.tryNow) { store.retryConnectionNow() }
                    .font(.footnote.weight(.semibold))
            }
        }
    }
}
