import XCTest
import AppKit

// Help > Keyboard Shortcuts (command-H): a read-only, searchable reference in a panel. Opens and closes with
// command-H, command-W and Esc; the search field has the keyboard; it remembers nothing between openings;
// arrows move through rows; nothing a person does to a row triggers anything; VoiceOver reads it row by row;
// it stays readable at the narrowest the panel allows.

@MainActor
final class KeyboardShortcutsSheetTests: XCTestCase {

    private typealias F = ShortcutListFixtures
    private typealias T = ShortcutTestSupport

    private var controller: KeyboardShortcutsController!

    override func setUp() {
        super.setUp()
        controller = KeyboardShortcutsController()
    }

    override func tearDown() {
        controller.close()
        controller = nil
        super.tearDown()
    }

    /// A small menu whose items are enabled and whose keys no catalogue entry uses.
    private func toolsMenu() -> NSMenu {
        F.mainMenu([F.top(F.menu("Tools", [
            F.item("Hard Reload", "r", [.option, .command]),
            F.item("Archive", "a", [.control, .command], enabled: false),
        ]))])
    }

    private func show(_ menu: NSMenu? = nil) throws -> (panel: KeyboardShortcutsPanel, view: KeyboardShortcutsView) {
        controller.show(mainMenu: menu ?? toolsMenu())
        return (try XCTUnwrap(controller.panel), try XCTUnwrap(controller.view))
    }

    private func settle(_ panel: NSPanel, _ view: KeyboardShortcutsView) {
        panel.contentView?.layoutSubtreeIfNeeded()
        view.layoutSubtreeIfNeeded()
        view.table.layoutSubtreeIfNeeded()
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        panel.contentView?.layoutSubtreeIfNeeded()
        view.table.layoutSubtreeIfNeeded()
    }

    private var dummyTextView: NSTextView { NSTextView() }

    // MARK: Opening and closing

    func testTheShortcutOpensTheSheetAndPressingItAgainClosesIt() {
        controller.toggle(mainMenu: toolsMenu(), over: nil)
        XCTAssertTrue(controller.isVisible, "first press opens")
        controller.toggle(mainMenu: toolsMenu(), over: nil)
        XCTAssertFalse(controller.isVisible, "second press closes")
        controller.toggle(mainMenu: toolsMenu(), over: nil)
        XCTAssertTrue(controller.isVisible, "and it can be opened again")
    }

    func testEscapeClosesThePanel() throws {
        let (panel, _) = try show()
        XCTAssertTrue(panel.isVisible)
        panel.cancelOperation(nil)
        XCTAssertFalse(panel.isVisible)
    }

    func testCommandWClosesThePanel() throws {
        let (panel, _) = try show()
        let handled = panel.performKeyEquivalent(with: T.key("w", [.command], code: 13))
        XCTAssertTrue(handled)
        XCTAssertFalse(panel.isVisible)
    }

    func testOtherCommandKeysDoNotCloseThePanel() throws {
        let (panel, _) = try show()
        _ = panel.performKeyEquivalent(with: T.key("w", [.command, .shift], code: 13))
        XCTAssertTrue(panel.isVisible, "shift-command-W is not command-W")
    }

    // MARK: Focus

    func testTheSearchFieldHasTheKeyboardWhenTheSheetOpens() throws {
        let (panel, view) = try show()
        let responder = panel.firstResponder
        let isFieldEditor = (responder as? NSText)?.delegate === view.searchField
        XCTAssertTrue(isFieldEditor || responder === view.searchField, "first responder is \(String(describing: responder))")
    }

    // MARK: Content, search and memory

    func testTheSheetListsEverySectionWhenOpened() throws {
        let (_, view) = try show()
        XCTAssertEqual(view.query, "")
        XCTAssertEqual(view.visibleSections.map(\.title).first, "Tools")
        XCTAssertGreaterThan(view.visibleSections.count, 1, "the catalogue's contexts follow the menu")
        let rowTotal = view.visibleSections.reduce(0) { $0 + $1.rows.count }
        XCTAssertEqual(view.rowCount, rowTotal + view.visibleSections.count, "one heading per section plus its rows")
        XCTAssertFalse(view.scroll.isHidden)
    }

    func testTypingFiltersTheList() throws {
        let (_, view) = try show()
        let full = view.rowCount
        view.query = "hard reload"
        XCTAssertEqual(view.visibleSections.map(\.title), ["Tools"])
        XCTAssertEqual(view.visibleSections.first?.rows.map(\.title), ["Hard Reload"])
        XCTAssertEqual(view.rowCount, 2, "a heading and the one row")
        XCTAssertLessThan(view.rowCount, full)
        view.query = ""
        XCTAssertEqual(view.rowCount, full, "clearing the search brings everything back")
    }

    func testASearchWithNoMatchShowsTheEmptyStateInsteadOfTheList() throws {
        let (_, view) = try show()
        view.query = "zzzzqqqq"
        XCTAssertEqual(view.rowCount, 0)
        XCTAssertTrue(view.scroll.isHidden, "the list gives way to the 'No shortcuts match' message")
        view.query = "reload"
        XCTAssertFalse(view.scroll.isHidden)
    }

    func testTheSheetRemembersNothingBetweenOpenings() throws {
        let (_, first) = try show()
        let fullCount = first.rowCount
        first.query = "zzz"
        XCTAssertEqual(first.rowCount, 0)
        controller.close()

        let (_, second) = try show()
        XCTAssertEqual(second.query, "")
        XCTAssertEqual(second.rowCount, fullCount)
        XCTAssertFalse(second.scroll.isHidden)
    }

    func testTheSheetReflectsTheMenuAsItIsWhenOpened() throws {
        let menu = toolsMenu()
        _ = try show(menu)
        controller.close()
        menu.items[0].submenu?.addItem(F.item("Brand New Thing", "b", [.option, .command]))
        let (_, view) = try show(menu)
        XCTAssertTrue(view.visibleSections.flatMap(\.rows).contains { $0.title == "Brand New Thing" })
    }

    // MARK: Selection

    func testArrowsMoveBetweenRowsSkippingHeadingsAndStopAtTheEnds() throws {
        let (_, view) = try show()
        let rows = view.visibleSections.flatMap(\.rows)
        XCTAssertGreaterThan(rows.count, 3)

        XCTAssertEqual(view.selectedRow, rows.first, "the first row, not a heading, starts selected")

        var visited = [try XCTUnwrap(view.selectedRow)]
        for _ in 0..<(rows.count + 5) {
            view.moveSelection(by: 1)
            let current = try XCTUnwrap(view.selectedRow, "a heading is never selected")
            if current == visited.last, visited.count == rows.count { break }
            if current != visited.last { visited.append(current) }
        }
        XCTAssertEqual(visited, rows, "down visits every row once, in order, across section headings")

        view.moveSelection(by: 1)
        XCTAssertEqual(view.selectedRow, rows.last, "down stops at the last row")

        for _ in 0..<(rows.count + 5) { view.moveSelection(by: -1) }
        XCTAssertEqual(view.selectedRow, rows.first, "up stops at the first row")
    }

    func testTheSearchFieldForwardsUpAndDownToTheList() throws {
        let (_, view) = try show()
        let first = view.selectedRow
        let down = view.control(view.searchField, textView: dummyTextView, doCommandBy: #selector(NSResponder.moveDown(_:)))
        XCTAssertTrue(down)
        let second = view.selectedRow
        XCTAssertNotEqual(second, first)
        let up = view.control(view.searchField, textView: dummyTextView, doCommandBy: #selector(NSResponder.moveUp(_:)))
        XCTAssertTrue(up)
        XCTAssertEqual(view.selectedRow, first)
    }

    func testEscapeInTheSearchFieldClosesThePanelRatherThanJustClearingIt() throws {
        let (panel, view) = try show()
        view.query = "reload"
        let handled = view.control(view.searchField, textView: dummyTextView, doCommandBy: #selector(NSResponder.cancelOperation(_:)))
        XCTAssertTrue(handled)
        XCTAssertFalse(panel.isVisible)
    }

    func testReturnInTheSearchFieldDoesNothing() throws {
        let (panel, view) = try show()
        view.moveSelection(by: 1)
        let selected = view.selectedRow
        let count = view.rowCount
        let handled = view.control(view.searchField, textView: dummyTextView, doCommandBy: #selector(NSResponder.insertNewline(_:)))
        XCTAssertTrue(handled, "Return is swallowed so nothing else reacts to it")
        XCTAssertEqual(view.selectedRow, selected)
        XCTAssertEqual(view.rowCount, count)
        XCTAssertTrue(panel.isVisible, "Return does not close the sheet")
        XCTAssertEqual(controller.view === view, true)
    }

    func testOtherEditingCommandsAreLeftToTheSearchField() throws {
        let (_, view) = try show()
        XCTAssertFalse(view.control(view.searchField, textView: dummyTextView, doCommandBy: #selector(NSResponder.deleteBackward(_:))))
    }

    func testActivatingARowDoesNothing() throws {
        let (_, view) = try show()
        XCTAssertNil(view.table.action, "a click runs nothing")
        XCTAssertNil(view.table.doubleAction, "a double-click runs nothing")
    }

    // MARK: VoiceOver

    private func indexes(_ view: KeyboardShortcutsView) -> (headings: [(Int, String)], rows: [(Int, ShortcutRow)]) {
        var headings: [(Int, String)] = [], rows: [(Int, ShortcutRow)] = []
        var i = 0
        for section in view.visibleSections {
            headings.append((i, section.title)); i += 1
            for row in section.rows { rows.append((i, row)); i += 1 }
        }
        return (headings, rows)
    }

    func testEachRowIsReadAsItsDescriptionThenItsKeysSpelledOut() throws {
        let (panel, view) = try show()
        settle(panel, view)
        let rows = indexes(view).rows

        let reload = try XCTUnwrap(rows.first { $0.1.title == "Hard Reload" })
        let cell = try XCTUnwrap(view.rowView(at: reload.0) as? ShortcutRowView)
        XCTAssertEqual(cell.accessibilityLabel(), "Hard Reload, Option Command R")

        for (index, row) in rows {
            let label = try XCTUnwrap((view.rowView(at: index) as? ShortcutRowView)?.accessibilityLabel(), "row \(row.title)")
            XCTAssertTrue(label.hasPrefix("\(row.title), \(row.spoken)"), "\(label)")
        }
    }

    func testADisabledMenuItemIsNotAnnouncedAsUnavailableOrDimmed() throws {
        let (panel, view) = try show()
        settle(panel, view)
        let archive = try XCTUnwrap(indexes(view).rows.first { $0.1.title == "Archive" })
        let cell = try XCTUnwrap(view.rowView(at: archive.0) as? ShortcutRowView)
        let label = try XCTUnwrap(cell.accessibilityLabel())
        XCTAssertFalse(label.contains("unavailable"), label)
        XCTAssertEqual(label, "Archive, Control Command A")
        let reload = try XCTUnwrap(indexes(view).rows.first { $0.1.title == "Hard Reload" })
        let reloadCell = try XCTUnwrap(view.rowView(at: reload.0) as? ShortcutRowView)
        XCTAssertEqual(cell.titleLabel.textColor, reloadCell.titleLabel.textColor, "a disabled item reads like an enabled one")
        XCTAssertEqual(cell.keysLabel.textColor, reloadCell.keysLabel.textColor)
    }

    func testAContextItemShowsItsStaticHintWhetherOrNotItIsEnabledNow() throws {
        let find = NSMenuItem(title: "Find\u{2026}", action: Selector(("terminalFind:")), keyEquivalent: "f")
        find.keyEquivalentModifierMask = .command
        find.isEnabled = false
        let menu = F.mainMenu([F.top(F.menu("Edit", [find]))])
        let (panel, view) = try show(menu)
        settle(panel, view)
        let row = try XCTUnwrap(indexes(view).rows.first { $0.1.title == "Find\u{2026}" })
        let cell = try XCTUnwrap(view.rowView(at: row.0) as? ShortcutRowView)
        XCTAssertEqual(cell.hintLabel.stringValue, "in a terminal or plan")
        XCTAssertFalse(cell.hintLabel.isHidden)
        XCTAssertTrue(try XCTUnwrap(cell.accessibilityLabel()).hasPrefix("Find\u{2026}, Command F, in a terminal or plan"), "hint follows the keys")
    }

    func testAConflictingRowAnnouncesWhatItClashesWith() throws {
        let menu = F.mainMenu([F.top(F.menu("Tools", [F.item("Jump One", "j", [.option, .command]), F.item("Jump Two", "j", [.option, .command])]))])
        let (panel, view) = try show(menu)
        settle(panel, view)
        let one = try XCTUnwrap(indexes(view).rows.first { $0.1.title == "Jump One" })
        let label = try XCTUnwrap((view.rowView(at: one.0) as? ShortcutRowView)?.accessibilityLabel())
        XCTAssertTrue(label.contains("also:") && label.contains("Jump Two"), label)
    }

    func testSectionHeadingsAreExposedAsHeadings() throws {
        let (panel, view) = try show()
        settle(panel, view)
        let headings = indexes(view).headings
        XCTAssertGreaterThan(headings.count, 1)
        for (index, title) in headings {
            let cell = try XCTUnwrap(view.rowView(at: index), "heading \(title)")
            XCTAssertEqual(cell.accessibilityRole()?.rawValue, "AXHeading", title)
            XCTAssertEqual(cell.accessibilityLabel(), title)
        }
    }

    func testTheSearchFieldAndListAreLabelledForVoiceOver() throws {
        let (_, view) = try show()
        XCTAssertEqual(view.searchField.accessibilityLabel(), "Search shortcuts")
        XCTAssertEqual(view.table.accessibilityLabel(), "Keyboard shortcuts")
    }

    // MARK: Each shortcut appears once

    func testARowShowsItsDescriptionAndKeysOnceNotOncePerTableColumn() throws {
        let (panel, view) = try show()
        settle(panel, view)
        for (index, row) in indexes(view).rows.prefix(5) {
            var titleCopies = 0
            for column in 0..<view.table.numberOfColumns {
                if let cell = view.table.view(atColumn: column, row: index, makeIfNecessary: true) as? ShortcutRowView,
                   cell.titleLabel.stringValue == row.title { titleCopies += 1 }
            }
            XCTAssertEqual(titleCopies, 1, "\"\(row.title)\" is drawn \(titleCopies) times in its row")
        }
    }

    // MARK: Layout

    func testTheKeyColumnIsNeverTruncatedAndNeverOverlapsTheDescriptionAtAnyPanelWidth() throws {
        let (panel, view) = try show()
        for width: CGFloat in [320, 560, 900] {
            panel.setContentSize(NSSize(width: width, height: 620))
            settle(panel, view)
            XCTAssertGreaterThanOrEqual(panel.contentView?.frame.width ?? 0, min(width, 320), "panel at \(width)")
            var measured = 0
            for index in 0..<view.rowCount {
                guard let cell = view.rowView(at: index) as? ShortcutRowView else { continue }
                cell.layoutSubtreeIfNeeded()
                let who = "'\(cell.titleLabel.stringValue)' at width \(width)"
                XCTAssertGreaterThan(cell.frame.width, 0, "row was laid out: \(who)")

                let keys = cell.keysLabel
                XCTAssertGreaterThanOrEqual(keys.frame.width + 0.5, keys.fittingSize.width, "keys are not truncated: \(who)")
                XCTAssertGreaterThanOrEqual(keys.frame.minX, -0.5, "keys start inside the row: \(who)")
                XCTAssertLessThanOrEqual(keys.frame.maxX, cell.bounds.width + 0.5, "keys end inside the row: \(who)")

                let titleRect = cell.convert(cell.titleLabel.bounds, from: cell.titleLabel)
                XCTAssertGreaterThan(titleRect.width, 20, "the description keeps usable width: \(who)")
                XCTAssertFalse(titleRect.intersects(keys.frame), "description and keys do not overlap: \(who)")
                measured += 1
            }
            XCTAssertGreaterThan(measured, 10, "rows were measured at width \(width)")
        }
    }
}
