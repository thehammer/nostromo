import Foundation

/// One-time copy of the app's preferences from the pre-rename defaults domain (`com.hammer.nostromo`) into
/// the current one (`dev.nostromo.mac`).
///
/// Runs only when the current domain is empty, so it never overwrites anything and never runs twice (the
/// flag it records keeps the domain non-empty). The legacy domain is only read, never changed or deleted,
/// so rolling back to an older build still finds its preferences.
enum LegacyDefaultsMigration {
    enum Outcome: Equatable {
        case migrated(keys: Int)
        case currentDomainNotEmpty
        case nothingToMigrate
    }

    static let legacyDomain = "com.hammer.nostromo"
    static let migratedFlagKey = "migratedFromLegacyDomain"

    /// `current` and `legacy` are injected so a test can use throwaway suites. In the app, `current` is
    /// `.standard` and `legacy` is the suite named `legacyDomain`.
    @discardableResult
    static func run(current: UserDefaults,
                    currentDomain: String,
                    legacy: UserDefaults,
                    legacyDomain: String = LegacyDefaultsMigration.legacyDomain) -> Outcome {
        guard (current.persistentDomain(forName: currentDomain) ?? [:]).isEmpty else {
            return .currentDomainNotEmpty
        }
        guard let old = legacy.persistentDomain(forName: legacyDomain), !old.isEmpty else {
            return .nothingToMigrate
        }
        for (key, value) in old { current.set(value, forKey: key) }
        current.set(true, forKey: migratedFlagKey)
        return .migrated(keys: old.count)
    }

    /// The real app's launch hook. QA instances (any other bundle id) keep their own preferences.
    static func runForRealApp(bundle: Bundle = .main) {
        guard let id = bundle.bundleIdentifier, id == "dev.nostromo.mac",
              let legacy = UserDefaults(suiteName: legacyDomain) else { return }
        run(current: .standard, currentDomain: id, legacy: legacy)
    }
}
