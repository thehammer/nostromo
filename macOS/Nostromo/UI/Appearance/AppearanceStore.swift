import AppKit
import Combine
import os

/// The one app-wide appearance (not per display): the operator's four settings, persisted at once, and the
/// `ResolvedAppearance` every main window draws. Views never poll it: they subscribe to `$resolved`, which
/// publishes only when what is drawn changes, so an idle app publishes nothing.
final class AppearanceStore: ObservableObject {

    /// What the store reads from the system; tests replace it.
    struct Environment {
        var reduceTransparency: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency }
        var increaseContrast: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast }
    }

    /// The JSON-encoded `AppearanceSettings`.
    static let settingsKey = "nostromo.settings.appearance"
    /// Hidden, no UI: `PaneKind` raw values drawn opaque whenever pane opacity is below 100% (the per-type
    /// performance fallback). Set with `defaults write <bundle id> nostromo.settings.appearance.opaqueForSpeed -array terminal`.
    static let opaqueForSpeedKey = "nostromo.settings.appearance.opaqueForSpeed"

    /// Under XCTest (the test bundle, or the app a test hosts) a throwaway suite, so no test reads or
    /// writes the operator's real setting.
    static let shared = AppearanceStore(defaults: NostromoHome.isRunningUnderTests
        ? UserDefaults(suiteName: "com.hammer.nostromo.tests.appearance.\(ProcessInfo.processInfo.processIdentifier)") ?? .standard
        : .standard)

    private static let log = Logger(subsystem: "com.hammer.nostromo.mac", category: "settings")

    @Published private(set) var settings: AppearanceSettings
    @Published private(set) var resolved: ResolvedAppearance

    private let defaults: UserDefaults
    private let environment: Environment
    private let opaqueForSpeed: Set<PaneKind>
    private var accessibilityObserver: NSObjectProtocol?

    init(defaults: UserDefaults, environment: Environment = .init()) {
        self.defaults = defaults
        self.environment = environment
        let loaded = Self.read(defaults)
        let speed = Self.readOpaqueForSpeed(defaults)
        self.opaqueForSpeed = speed
        self.settings = loaded
        self.resolved = ResolvedAppearance.resolve(loaded, reduceTransparency: environment.reduceTransparency(),
                                                   increaseContrast: environment.increaseContrast(),
                                                   opaqueForSpeed: speed)
        accessibilityObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in self?.republish() }
    }

    deinit {
        if let accessibilityObserver { NSWorkspace.shared.notificationCenter.removeObserver(accessibilityObserver) }
    }

    // MARK: - Changes (each clamps, writes at once, republishes only on change)

    func setPaneOpacity(_ value: Double) {
        var next = settings
        next.paneOpacity = value
        apply(next)
    }

    func setBackdropDim(_ value: Double) {
        var next = settings
        next.backdropDim = value
        apply(next)
    }

    func setBackdrop(_ source: BackdropSource) {
        var next = settings
        next.backdrop = source
        apply(next)
    }

    func setSidebarRowStyle(_ style: SidebarRowStyle) {
        var next = settings
        next.sidebarRowStyle = style
        apply(next)
    }

    /// Stores the colour's own components, alpha dropped.
    func setCustomColor(_ color: NSColor) {
        var next = settings
        next.customColor = AppearanceRGB(color)
        apply(next)
    }

    func restoreDefaults() {
        defaults.removeObject(forKey: Self.settingsKey)
        settings = .defaults
        republish()
    }

    // MARK: - Private

    private func apply(_ candidate: AppearanceSettings) {
        let next = candidate.clamped()
        guard next != settings else { return }
        if let data = try? JSONEncoder().encode(next) { defaults.set(data, forKey: Self.settingsKey) }
        settings = next
        republish()
    }

    private func republish() {
        let next = ResolvedAppearance.resolve(settings, reduceTransparency: environment.reduceTransparency(),
                                              increaseContrast: environment.increaseContrast(),
                                              opaqueForSpeed: opaqueForSpeed)
        if next != resolved { resolved = next }
    }

    private static func read(_ defaults: UserDefaults) -> AppearanceSettings {
        guard let stored = defaults.object(forKey: settingsKey) else { return .defaults }
        if let data = stored as? Data, let decoded = try? JSONDecoder().decode(AppearanceSettings.self, from: data) {
            return decoded.clamped()
        }
        log.error("Unreadable appearance setting; using the defaults")
        return .defaults
    }

    private static func readOpaqueForSpeed(_ defaults: UserDefaults) -> Set<PaneKind> {
        Set((defaults.stringArray(forKey: opaqueForSpeedKey) ?? []).compactMap(PaneKind.init(rawValue:)))
    }
}
