// Nostromo iOS — NostromoShortcuts.swift
//
// The phrases Siri knows with no setup. Apple requires each to name the app.

import AppIntents

struct NostromoShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(intent: NeedsMeIntent(),
                    phrases: [
                        "Does anything need me in \(.applicationName)",
                        "What needs me in \(.applicationName)",
                        "\(.applicationName) status",
                    ],
                    shortTitle: "What needs me",
                    systemImageName: "bell.badge")
    }
}
