import XCTest

/// The one-time copy of preferences from the pre-rename defaults domain. Uses throwaway suites only; the
/// real legacy personal-prefix and `dev.nostromo.mac` domains are never touched.
final class LegacyDefaultsMigrationTests: XCTestCase {
    private var currentName = ""
    private var legacyName = ""
    private var current: UserDefaults!
    private var legacy: UserDefaults!

    override func setUp() {
        super.setUp()
        let id = UUID().uuidString
        currentName = "test.migration.current.\(id)"
        legacyName = "test.migration.legacy.\(id)"
        current = UserDefaults(suiteName: currentName)
        legacy = UserDefaults(suiteName: legacyName)
    }

    override func tearDown() {
        current.removePersistentDomain(forName: currentName)
        legacy.removePersistentDomain(forName: legacyName)
        super.tearDown()
    }

    private func migrate() -> LegacyDefaultsMigration.Outcome {
        LegacyDefaultsMigration.run(current: current, currentDomain: currentName, legacy: legacy, legacyDomain: legacyName)
    }

    func testCopiesLegacyKeysWhenCurrentDomainIsEmpty() {
        legacy.set("dark", forKey: "Appearance")
        legacy.set(3, forKey: "Count")

        XCTAssertEqual(migrate(), .migrated(keys: 2))
        XCTAssertEqual(current.string(forKey: "Appearance"), "dark")
        XCTAssertEqual(current.integer(forKey: "Count"), 3)
        XCTAssertTrue(current.bool(forKey: LegacyDefaultsMigration.migratedFlagKey))
    }

    func testNeverDeletesOrChangesTheLegacyDomain() {
        legacy.set("dark", forKey: "Appearance")
        _ = migrate()

        XCTAssertEqual(legacy.string(forKey: "Appearance"), "dark")
        XCTAssertNil(legacy.object(forKey: LegacyDefaultsMigration.migratedFlagKey))
    }

    func testRunsOnlyOnce() {
        legacy.set("dark", forKey: "Appearance")
        _ = migrate()
        current.removeObject(forKey: "Appearance")
        legacy.set("light", forKey: "Appearance")

        XCTAssertEqual(migrate(), .currentDomainNotEmpty)
        XCTAssertNil(current.string(forKey: "Appearance"))
    }

    func testDoesNotOverwriteANonEmptyCurrentDomain() {
        current.set("mine", forKey: "Appearance")
        legacy.set("dark", forKey: "Appearance")

        XCTAssertEqual(migrate(), .currentDomainNotEmpty)
        XCTAssertEqual(current.string(forKey: "Appearance"), "mine")
        XCTAssertNil(current.object(forKey: LegacyDefaultsMigration.migratedFlagKey))
    }

    func testNothingToMigrateLeavesCurrentEmpty() {
        XCTAssertEqual(migrate(), .nothingToMigrate)
        XCTAssertTrue((current.persistentDomain(forName: currentName) ?? [:]).isEmpty)
    }
}
