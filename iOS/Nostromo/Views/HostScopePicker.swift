// Nostromo iOS — HostScopePicker.swift
//
// The one control that says whose content the Focuses, Perri and Queue tabs show: All, Work,
// Personal, or one Mac by name (W11 slice 2). The selection lives in `DaemonStore` (persisted), so
// every tab shows the same one. A compact menu for a navigation-bar toolbar item (each tab places it there): it fits an
// iPhone's width and an iPad's, in either size class. Hidden while there is only one Mac, since there is nothing to choose between.
//
// Read-only like the rest of the phone: choosing a scope changes what is drawn, nothing is sent.

import SwiftUI
import NostromoKit

/// What the primary's own rows are called when a Mac name is shown. The server sends no label for
/// itself, so this is the phone's word for it.
enum HostNames {
    static let primary = "This Mac"
}

struct HostScopePicker: View {
    @EnvironmentObject var store: DaemonStore

    var body: some View {
        let hosts = store.hostEntries(primaryName: HostNames.primary)
        if hosts.count > 1 {
            let options = HostScopeOptions.options(for: hosts)
            let current = store.effectiveScope(primaryName: HostNames.primary)
            let narrowed = current != .all
            Menu {
                Picker("Show", selection: Binding(
                    get: { store.effectiveScope(primaryName: HostNames.primary) },
                    set: { store.selectScope($0) }
                )) {
                    ForEach(options, id: \.self) { scope in
                        Text(HostScopeOptions.label(for: scope))
                            .accessibilityLabel(HostScopeOptions.accessibilityLabel(for: scope))
                            .tag(scope)
                    }
                }
            } label: {
                // A narrowed list must never be mistaken for the whole one: the scope's name shows next
                // to the icon (dropped, leaving the filled icon, when it does not fit).
                if narrowed {
                    ViewThatFits(in: .horizontal) {
                        // A navigation-bar item draws a Label as its icon alone unless told otherwise.
                        Label(HostScopeOptions.label(for: current), systemImage: Self.icon(narrowed: true))
                            .labelStyle(.titleAndIcon)
                        Image(systemName: Self.icon(narrowed: true))
                    }
                } else {
                    Image(systemName: Self.icon(narrowed: false))
                }
            }
            .accessibilityLabel("Which Macs to show")
            .accessibilityValue(HostScopeOptions.accessibilityLabel(for: current))
        }
    }

    private static func icon(narrowed: Bool) -> String {
        narrowed ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease.circle"
    }
}

/// The line under a Mac's name when it is not connected: when it was last heard from.
struct LastKnownCaption: View {
    let text: String?

    var body: some View {
        if let text {
            Text(text).font(.caption2).foregroundStyle(.secondary)
        }
    }
}
