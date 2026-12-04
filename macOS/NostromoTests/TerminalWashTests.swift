import XCTest
import AppKit

// The terminal pane under translucency (docs/prds/sidebar-appearance.md, "What every pane owes under
// translucency", Terminal row; slice 2 items 7 and 8): cells with the terminal's default background take the
// pane's wash, cells a program colours keep their solid colour, and a terminal drawn opaque is truly opaque.
//
// These are source-level checks, deliberately. `NostromoTerminalView` and `TerminalPaneHostView` import
// SwiftTerm, which the test bundle must not link (`TerminalFitnessTests`, T5), so a host cannot be built here
// and no cell can be read back. The behaviour that can be driven without SwiftTerm is driven elsewhere: the
// header, drawer and wash in `TerminalPaneHeaderViewTests`, `StagingDrawerViewTests` and
// `AppearanceLayoutTests`. What is left here is the wiring that makes the SwiftTerm views take part:
//   - the host's own layer paints nothing and it carries the pane's one `.terminal` wash at its back;
//   - the terminal view keeps `Theme.bg` as its native default background but draws it at opacity 0 (so
//     default-background cells show the wash, and cells a program colours, reverse video, the caret and the
//     selection stay opaque, which is what makes vim's status line and htop's bars still look right);
//   - the host raises the terminal's opacity to 1 exactly when its pane is drawn opaque (Reduce
//     Transparency, Increase Contrast, the speed fallback), driven from the wash's own publication.
// The per-cell result itself (an explicit background is kept, the default one is not painted) is SwiftTerm's
// behaviour at the pinned 1.18.0 and is for the operator's screen check (slice 2 item 8).

final class TerminalWashTests: XCTestCase {

    private static var appSources: URL {
        URL(fileURLWithPath: #filePath)           // …/macOS/NostromoTests/TerminalWashTests.swift
            .deletingLastPathComponent()           // …/macOS/NostromoTests
            .deletingLastPathComponent()           // …/macOS
            .appendingPathComponent("Nostromo")
    }

    private func source(_ relativePath: String) throws -> String {
        try String(contentsOf: Self.appSources.appendingPathComponent(relativePath), encoding: .utf8)
    }

    /// Source without comment-only lines, so prose that mentions a call does not satisfy or break a check.
    private func code(_ relativePath: String) throws -> String {
        try source(relativePath).components(separatedBy: "\n")
            .filter { !$0.trimmingCharacters(in: .whitespaces).hasPrefix("//") }
            .joined(separator: "\n")
    }

    private func matches(_ pattern: String, in text: String) -> Bool {
        text.range(of: pattern, options: .regularExpression) != nil
    }

    // MARK: The host

    func testTheHostCarriesOneTerminalWash() throws {
        let host = try code("UI/Terminal/TerminalPaneHostView.swift")
        XCTAssertTrue(matches(#"PaneWashView\.install\(\s*in:\s*self,\s*kind:\s*\.terminal\s*\)"#, in: host),
                      "the terminal host installs a .terminal wash in itself")
        XCTAssertEqual(host.components(separatedBy: "PaneWashView.install(").count - 1, 1, "exactly one wash per host")
    }

    func testTheHostsOwnLayerAndItsConnectingViewPaintNoFill() throws {
        let host = try code("UI/Terminal/TerminalPaneHostView.swift")
        XCTAssertFalse(matches(#"(?m)^\s*layer\?\.backgroundColor\s*=\s*Theme\.bg(Bar)?\.cgColor"#, in: host),
                       "a fill on the host's own layer would sit over the backdrop and under the wash: two translucent layers compound")
        XCTAssertFalse(matches(#"connectingView\.layer\?\.backgroundColor\s*=\s*Theme\.bg(Bar)?\.cgColor"#, in: host),
                       "the connecting label sits on the pane's wash")
    }

    func testTheHostDrivesItsTerminalsOpacityFromTheTerminalWash() throws {
        let host = try code("UI/Terminal/TerminalPaneHostView.swift")
        XCTAssertTrue(matches(#"onWashChange"#, in: host), "the host listens to its wash")
        XCTAssertTrue(matches(#"valueToApply\(forPaneOpacity:[^\n]*opacity\(for:\s*\.terminal\)"#, in: host),
                      "the terminal's opacity follows the resolved opacity for terminals, through the gate")
        XCTAssertEqual(host.components(separatedBy: "backgroundOpacity =").count - 1, 1,
                       "the only write to the terminal's opacity is the gated one (each write is a full refresh)")
    }

    // MARK: The terminal view

    func testTheTerminalViewKeepsThemeBgAsItsDefaultBackgroundButDrawsItAtOpacityZero() throws {
        let view = try code("UI/Terminal/NostromoTerminalView.swift")
        XCTAssertTrue(matches(#"nativeBackgroundColor\s*=\s*Theme\.bg\b"#, in: view),
                      "programs that ask for the terminal's background still get Theme.bg")
        XCTAssertTrue(matches(#"backgroundOpacity\s*=\s*0\b"#, in: view),
                      "default-background cells are not painted, so the wash shows")
    }
}
