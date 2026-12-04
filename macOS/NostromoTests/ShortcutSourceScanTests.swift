import XCTest
import AppKit

// Fitness function: a source file that handles keys must be accounted for in the Keyboard Shortcuts catalogue
// (so the sheet lists its keys) or carry a written reason in `ShortcutCatalog.allowlist`. See docs/keyboard-shortcuts.md.

@MainActor
final class ShortcutSourceScanTests: XCTestCase {

    /// Key handling in AppKit (`keyCode`, `keyDown`/`keyUp`, `performKeyEquivalent`, key monitors, key equivalents on
    /// controls, `cancelOperation`) and in SwiftUI (`.keyboardShortcut(`, `.onKeyPress`, `.onExitCommand`, `.onMoveCommand`).
    private static let keyHandlingPattern = [
        #"event\.keyCode"#, #"\.keyCode =="#, "charactersIgnoringModifiers", "performKeyEquivalent",
        #"override func key(Down|Up)"#, #"keyEquivalent(:| =) *"[^"]"#, "keyEquivalentModifierMask",
        #"SidebarKeyboard\.classify"#, "cancelOperation", "commandSelector",
        #"add(Local|Global)MonitorForEvents\([^)]{0,120}\.key(Down|Up)"#,
        #"\.keyboardShortcut\("#, #"\.onKeyPress"#, #"\.onExitCommand"#, #"\.onMoveCommand"#,
        #"\.keyUp\b"#,
    ].joined(separator: "|")

    /// …/macOS/NostromoTests/ShortcutSourceScanTests.swift -> …/macOS/Nostromo
    private static var sourceRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Nostromo")
    }

    /// Every .swift file under the app, as a path relative to the root.
    private static func swiftFiles() throws -> [String] {
        let root = sourceRoot
        let enumerator = try XCTUnwrap(FileManager.default.enumerator(at: root, includingPropertiesForKeys: nil))
        var out: [String] = []
        for case let url as URL in enumerator where url.pathExtension == "swift" {
            out.append(String(url.path.dropFirst(root.path.count + 1)))
        }
        return out.sorted()
    }

    func testEveryKeyHandlingFileIsInTheCatalogueOrTheAllowlist() throws {
        let regex = try NSRegularExpression(pattern: Self.keyHandlingPattern)
        let catalogued = Set(ShortcutCatalog.entries.flatMap(\.sources))
        var uncovered: [String] = []
        for path in try Self.swiftFiles() {
            let text = try String(contentsOf: Self.sourceRoot.appendingPathComponent(path), encoding: .utf8)
            guard regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil else { continue }
            let basename = (path as NSString).lastPathComponent
            if catalogued.contains(basename) || ShortcutCatalog.allowlist[path] != nil { continue }
            uncovered.append(path)
        }
        XCTAssertTrue(uncovered.isEmpty, """
            These files handle keys but are not in the Keyboard Shortcuts catalogue or allowlist:
            \(uncovered.map { "  - \($0)" }.joined(separator: "\n"))
            Add a ShortcutCatalog entry (so the sheet lists the keys), or add the path (relative to macOS/Nostromo) \
            to ShortcutCatalog.allowlist with a reason. See docs/keyboard-shortcuts.md.
            """)
    }

    func testEveryCatalogueSourceNameExistsOnDisk() throws {
        let basenames = Set(try Self.swiftFiles().map { ($0 as NSString).lastPathComponent })
        let missing = Set(ShortcutCatalog.entries.flatMap(\.sources)).filter { !basenames.contains($0) }.sorted()
        XCTAssertTrue(missing.isEmpty, "Catalogue sources that are not files under macOS/Nostromo (renamed or deleted?): \(missing)")
    }

    func testEveryAllowlistKeyExistsOnDisk() throws {
        let files = Set(try Self.swiftFiles())
        let missing = ShortcutCatalog.allowlist.keys.filter { !files.contains($0) }.sorted()
        XCTAssertTrue(missing.isEmpty, "Allowlist paths that are not files under macOS/Nostromo (renamed or deleted?): \(missing)")
    }

    func testEveryAllowlistEntryGivesAReason() {
        let blank = ShortcutCatalog.allowlist.filter { $0.value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }.keys.sorted()
        XCTAssertTrue(blank.isEmpty, "Allowlist entries need a reason: \(blank)")
    }

    func testTheScanFindsTheFilesItShould() throws {
        // Guards against the scan silently matching nothing (wrong root, broken pattern).
        let regex = try NSRegularExpression(pattern: Self.keyHandlingPattern)
        var hits = 0
        for path in try Self.swiftFiles() {
            let text = try String(contentsOf: Self.sourceRoot.appendingPathComponent(path), encoding: .utf8)
            if regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil { hits += 1 }
        }
        XCTAssertGreaterThan(hits, 20, "the app has many key-handling files; the scan should see them")
    }
}
