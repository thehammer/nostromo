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
        AppShortcut(intent: JobsIntent(),
                    phrases: [
                        "How are my jobs in \(.applicationName)",
                        "What jobs are running in \(.applicationName)",
                        "\(.applicationName) jobs",
                    ],
                    shortTitle: "Jobs",
                    systemImageName: "gearshape.2")
        AppShortcut(intent: ReviewsIntent(),
                    phrases: [
                        "Any PRs waiting on me in \(.applicationName)",
                        "Any reviews waiting on me in \(.applicationName)",
                        "\(.applicationName) reviews",
                    ],
                    shortTitle: "Reviews",
                    systemImageName: "arrow.triangle.pull")
    }
}
