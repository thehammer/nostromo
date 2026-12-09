// Nostromo iOS — VisibleScreenRegistry.swift
//
// What the app's root views say they are showing right now, for `ScreenCaptureEligibility` (the rule
// that decides whether a screenshot may be offered for sending). The same shape as `ChatCovers`:
//   * `.reportsScreen(_:)` on a root view registers the `VisibleScreen` it shows while it is on screen
//     and updates it as it changes (the hosts a list shows follow the Mac scope);
//   * `.reportsPrompt(_:)` registers a prompt the screen must not be photographed under (a Face ID
//     unlock, the approval reader).
// Every screen that is on screen counts (a sheet over a list shows both), so the rule is asked of all
// of them. Outside a registry (none in the environment) a reporter does nothing. Not observable: it is
// read at the moment of a screenshot, never drawn from.

import SwiftUI
import NostromoKit

@MainActor
final class VisibleScreenRegistry {
    private var screens: [String: VisibleScreen] = [:]
    private var prompts: Set<String> = []

    /// Every screen reported and not yet gone.
    var current: [VisibleScreen] { Array(screens.values) }
    var promptUp: Bool { !prompts.isEmpty }

    func set(_ key: String, screen: VisibleScreen?) { screens[key] = screen }

    func setPrompt(_ key: String, up: Bool) {
        if up { prompts.insert(key) } else { prompts.remove(key) }
    }
}

private struct VisibleScreensKey: EnvironmentKey {
    static let defaultValue: VisibleScreenRegistry? = nil
}

extension EnvironmentValues {
    /// Where root views report what they show; set once by `ContentView`.
    var visibleScreens: VisibleScreenRegistry? {
        get { self[VisibleScreensKey.self] }
        set { self[VisibleScreensKey.self] = newValue }
    }
}

private struct ScreenReporter: ViewModifier {
    let screen: VisibleScreen
    @Environment(\.visibleScreens) private var registry
    @State private var key = UUID().uuidString

    func body(content: Content) -> some View {
        content
            .onAppear { registry?.set(key, screen: screen) }
            .onChange(of: screen) { _, new in registry?.set(key, screen: new) }
            .onDisappear { registry?.set(key, screen: nil) }
    }
}

private struct PromptReporter: ViewModifier {
    let isUp: Bool
    @Environment(\.visibleScreens) private var registry
    @State private var key = UUID().uuidString

    func body(content: Content) -> some View {
        content
            .onAppear { registry?.setPrompt(key, up: isUp) }
            .onChange(of: isUp) { _, up in registry?.setPrompt(key, up: up) }
            .onDisappear { registry?.setPrompt(key, up: false) }
    }
}

extension View {
    /// Says what this view shows while it is on screen.
    func reportsScreen(_ screen: VisibleScreen) -> some View {
        modifier(ScreenReporter(screen: screen))
    }

    /// Says a prompt this view presents is up (the screen must not be offered for sending meanwhile).
    func reportsPrompt(_ isUp: Bool) -> some View {
        modifier(PromptReporter(isUp: isUp))
    }
}
