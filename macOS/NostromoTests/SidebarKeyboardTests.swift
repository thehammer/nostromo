import XCTest
import AppKit

// The sidebar's keyboard rules with no views in them (SidebarKeyboard.swift): which keys the focus list
// uses and which it swallows, the cursor over the focus rows (headers are not in it), where the keyboard
// goes after a switch, and what the ⌘; shortcut does from each state.

final class SidebarKeyboardClassifyTests: XCTestCase {

    private let noModifiers: [NSEvent.ModifierFlags] = [
        [], .shift, .option, .control, [.shift, .option], [.shift, .control], [.option, .control], [.shift, .option, .control],
    ]

    private let used: [UInt16: SidebarListKey] = [126: .up, 125: .down, 36: .commit, 76: .commit, 53: .escape]

    func testTheListUsesUpDownReturnEnterAndEscape() {
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 126, modifiers: []), .up)
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 125, modifiers: []), .down)
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 36, modifiers: []), .commit, "Return")
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 76, modifiers: []), .commit, "keypad Enter")
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 53, modifiers: []), .escape)
    }

    func testARepeatOfReturnEnterOrEscapeIsSwallowedButArrowsMayRepeat() {
        for code: UInt16 in [36, 76, 53] {
            XCTAssertEqual(SidebarKeyboard.classify(keyCode: code, modifiers: [], isRepeat: true), .swallow, "key code \(code)")
        }
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 126, modifiers: [], isRepeat: true), .up)
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 125, modifiers: [], isRepeat: true), .down)
    }

    func testCommandOptionOrControlMakesEveryKeySwallowed() {
        for code in used.keys {
            for modifiers: NSEvent.ModifierFlags in [.command, .option, .control, [.command, .shift], [.option, .control]] {
                XCTAssertEqual(SidebarKeyboard.classify(keyCode: code, modifiers: modifiers), .swallow,
                               "key code \(code) with \(modifiers.rawValue)")
            }
        }
    }

    func testShiftAloneIsIgnoredForArrowsAndSwallowsReturnAndEscape() {
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 126, modifiers: .shift), .up)
        XCTAssertEqual(SidebarKeyboard.classify(keyCode: 125, modifiers: .shift), .down)
        for code: UInt16 in [36, 76, 53] {
            XCTAssertEqual(SidebarKeyboard.classify(keyCode: code, modifiers: .shift), .swallow, "Shift with key code \(code)")
        }
    }

    func testLettersAndDigitsAreSwallowedWithAndWithoutModifiers() {
        // ANSI key codes: the letter and digit keys.
        let letters: [UInt16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15, 16, 17, 31, 32, 34, 35, 37, 38, 40, 45, 46]
        let digits: [UInt16] = [18, 19, 20, 21, 22, 23, 25, 26, 28, 29]
        for code in letters + digits {
            for modifiers in noModifiers {
                XCTAssertEqual(SidebarKeyboard.classify(keyCode: code, modifiers: modifiers), .swallow,
                               "key code \(code) with \(modifiers.rawValue)")
            }
        }
    }

    func testTabSpaceDeleteAndLeftRightAreSwallowedWithAndWithoutModifiers() {
        let named: [(String, UInt16)] = [("Tab", 48), ("Space", 49), ("Delete", 51), ("Left", 123), ("Right", 124)]
        for (name, code) in named {
            for modifiers in noModifiers {
                XCTAssertEqual(SidebarKeyboard.classify(keyCode: code, modifiers: modifiers), .swallow,
                               "\(name) with \(modifiers.rawValue)")
            }
        }
    }

    func testEveryOtherKeyCodeIsSwallowed() {
        for code in UInt16(0) ... 127 where used[code] == nil {
            XCTAssertEqual(SidebarKeyboard.classify(keyCode: code, modifiers: []), .swallow, "key code \(code)")
        }
    }

    // MARK: Reordering (⌥⌘↑ / ⌥⌘↓)

    func testOptionCommandUpAndDownReorder() {
        // A real arrow key also carries .numericPad and .function; Caps Lock does not matter.
        let flags: [NSEvent.ModifierFlags] = [
            [.option, .command], [.option, .command, .numericPad, .function], [.option, .command, .capsLock],
        ]
        for modifiers in flags {
            for isRepeat in [false, true] {
                XCTAssertEqual(SidebarKeyboard.classify(keyCode: 126, modifiers: modifiers, isRepeat: isRepeat), .moveUp,
                               "up with \(modifiers.rawValue), repeat \(isRepeat)")
                XCTAssertEqual(SidebarKeyboard.classify(keyCode: 125, modifiers: modifiers, isRepeat: isRepeat), .moveDown,
                               "down with \(modifiers.rawValue), repeat \(isRepeat)")
            }
        }
    }

    func testAnyOtherModifierCombinationDoesNotReorder() {
        let others: [NSEvent.ModifierFlags] = [
            .command, .option, .control, [.command, .shift], [.option, .shift], [.command, .control], [.option, .control],
            [.option, .command, .shift], [.option, .command, .control], [.option, .command, .control, .shift],
        ]
        for code: UInt16 in [126, 125] {
            for modifiers in others {
                XCTAssertEqual(SidebarKeyboard.classify(keyCode: code, modifiers: modifiers.union([.numericPad, .function])),
                               .swallow, "key code \(code) with \(modifiers.rawValue)")
            }
        }
    }

    func testOptionCommandWithAnyOtherKeyIsSwallowed() {
        for code in UInt16(0) ... 127 where code != 125 && code != 126 {
            XCTAssertEqual(SidebarKeyboard.classify(keyCode: code, modifiers: [.option, .command]), .swallow,
                           "key code \(code)")
        }
    }
}

final class SidebarListNavigatorTests: XCTestCase {

    private func focus(_ id: String, tag: String = "cody", path: String? = "/Users/test/Code/kb-repo",
                       builtIn: Bool = false, org: String? = nil) -> Focus {
        Focus(id: id, agentTag: tag, projectPath: path, isBuiltIn: builtIn, org: org)
    }

    /// An org header (two orgs), a repo header (two focuses share a repo) and focus rows around them.
    private var fixture: [Focus] {
        [
            focus("fred", tag: "fred", path: nil, builtIn: true, org: "Carefeed"),
            focus("mother", tag: "mother", path: nil, builtIn: true, org: "Carefeed"),
            focus("a", tag: "cody"),
            focus("b", tag: "dora"),
            focus("solo", tag: "cody", path: "/Users/test/Code/zed-repo"),
            focus("p1", tag: "cody", path: "/Users/test/Code/side-project", org: "Personal"),
        ]
    }

    private var navigator: SidebarListNavigator {
        let rows = buildNavRows(fixture)
        let ids: [String] = rows.compactMap { if case .focus(let f, _, _, _) = $0 { return f.id } else { return nil } }
        return SidebarListNavigator(ids: ids)
    }

    // MARK: Start

    func testItStartsOnTheActiveFocusElseTheFirstRow() {
        let nav = SidebarListNavigator(ids: ["x", "y", "z"])
        XCTAssertEqual(nav.start(activeId: "y"), 1)
        XCTAssertEqual(nav.start(activeId: "z"), 2)
        XCTAssertEqual(nav.start(activeId: "gone"), 0, "an active focus with no row starts at the first")
        XCTAssertEqual(nav.start(activeId: nil), 0)
    }

    func testAnEmptyListHasNoStart() {
        let nav = SidebarListNavigator(ids: [])
        XCTAssertNil(nav.start(activeId: nil))
        XCTAssertNil(nav.start(activeId: "x"))
    }

    // MARK: Move

    func testMovingStopsAtBothEnds() {
        let nav = SidebarListNavigator(ids: ["x", "y", "z"])
        XCTAssertEqual(nav.move(0, by: -1), 0, "up at the top stays")
        XCTAssertEqual(nav.move(2, by: 1), 2, "down at the bottom stays")
        XCTAssertEqual(nav.move(0, by: 1), 1)
        XCTAssertEqual(nav.move(1, by: 1), 2)
        XCTAssertEqual(nav.move(2, by: -1), 1)
        XCTAssertEqual(nav.move(1, by: 50), 2, "a long jump clamps")
        XCTAssertEqual(nav.move(1, by: -50), 0)
    }

    func testMovingInAnEmptyListChangesNothing() {
        XCTAssertEqual(SidebarListNavigator(ids: []).move(0, by: 1), 0)
    }

    func testASingleRowListNeverMoves() {
        let nav = SidebarListNavigator(ids: ["only"])
        XCTAssertEqual(nav.move(0, by: 1), 0)
        XCTAssertEqual(nav.move(0, by: -1), 0)
    }

    // MARK: Finding a focus again

    func testItFindsAnIdsPlaceSoAHighlightCanFollowItsFocus() {
        let nav = SidebarListNavigator(ids: ["x", "y", "z"])
        XCTAssertEqual(nav.index(of: "x"), 0)
        XCTAssertEqual(nav.index(of: "z"), 2)
        XCTAssertNil(nav.index(of: "gone"))
    }

    // MARK: Built from the real rows

    func testTheFixtureReallyHasOrgAndRepoHeaders() {
        let rows = buildNavRows(fixture)
        XCTAssertTrue(rows.contains { if case .orgHeader = $0 { return true } else { return false } }, "an org header")
        XCTAssertTrue(rows.contains { if case .repoHeader = $0 { return true } else { return false } }, "a repo header")
    }

    func testTheIdsAreTheFocusRowsOnlyInDisplayOrder() {
        let rows = buildNavRows(fixture)
        let focusIds: [String] = rows.compactMap { if case .focus(let f, _, _, _) = $0 { return f.id } else { return nil } }
        let headerCount = rows.count - focusIds.count
        XCTAssertGreaterThanOrEqual(headerCount, 3, "two org headers and a repo header sit among the rows")

        let nav = navigator
        XCTAssertEqual(nav.ids, focusIds)
        XCTAssertEqual(Set(nav.ids), Set(fixture.map(\.id)), "every focus has a row and nothing else does")
        XCTAssertEqual(nav.ids.count, fixture.count)
    }

    func testDownFromTheLastRowBeforeAHeaderLandsOnTheNextFocusNotTheHeader() throws {
        let rows = buildNavRows(fixture)
        let nav = navigator
        // Every focus row that is followed by a header: the cursor must step over it to the next focus row.
        var crossings = 0
        for (index, row) in rows.enumerated() {
            guard case .focus(let here, _, _, _) = row, index + 1 < rows.count else { continue }
            if case .focus = rows[index + 1] { continue }
            let next = rows[(index + 1)...].compactMap { r -> String? in
                if case .focus(let f, _, _, _) = r { return f.id } else { return nil }
            }.first
            guard let next else { continue }
            let from = try XCTUnwrap(nav.ids.firstIndex(of: here.id))
            XCTAssertEqual(nav.ids[nav.move(from, by: 1)], next, "from \(here.id) over the header")
            XCTAssertEqual(nav.ids[nav.move(from + 1, by: -1)], here.id, "and back up again")
            crossings += 1
        }
        XCTAssertGreaterThanOrEqual(crossings, 2, "the fixture crosses at least a repo header and an org header")
    }
}

final class KeyboardPlacementTests: XCTestCase {

    private func choose(_ saved: Bool, _ current: Bool, _ repl: Bool, _ terminal: Bool) -> KeyboardPlacement {
        SidebarKeyboard.choose(savedIsUsable: saved, currentIsInsideNewContent: current, hasReplInput: repl, hasTerminal: terminal)
    }

    func testAUsableSavedResponderWinsOverEverything() {
        for current in [false, true] {
            for repl in [false, true] {
                for terminal in [false, true] {
                    XCTAssertEqual(choose(true, current, repl, terminal), .saved, "current \(current) repl \(repl) terminal \(terminal)")
                }
            }
        }
    }

    func testWhatTheNewContentAlreadyPlacedComesNext() {
        for repl in [false, true] {
            for terminal in [false, true] {
                XCTAssertEqual(choose(false, true, repl, terminal), .keepCurrent, "repl \(repl) terminal \(terminal)")
            }
        }
    }

    func testThenTheMessageInputBeforeTheTerminal() {
        XCTAssertEqual(choose(false, false, true, true), .replInput)
        XCTAssertEqual(choose(false, false, true, false), .replInput)
    }

    func testThenTheFirstTerminal() {
        XCTAssertEqual(choose(false, false, false, true), .firstTerminal)
    }

    func testOtherwiseNowhere() {
        XCTAssertEqual(choose(false, false, false, false), .none)
    }
}

final class SidebarShortcutActionTests: XCTestCase {

    private let collapsed = [SidebarState(isOpen: false, isPinned: true), SidebarState(isOpen: false, isPinned: false)]
    private let open = [SidebarState(isOpen: true, isPinned: true), SidebarState(isOpen: true, isPinned: false)]

    func testCollapsedOpensAndEngagesWhateverHoldsTheKeyboard() {
        for state in collapsed {
            for holding in [false, true] {
                XCTAssertEqual(SidebarKeyboard.onShortcut(state: state, listHasKeyboard: holding), .openAndEngage,
                               "pinned \(state.isPinned) holding \(holding)")
            }
        }
    }

    func testOpenAndNotHoldingTheKeyboardEngages() {
        for state in open {
            XCTAssertEqual(SidebarKeyboard.onShortcut(state: state, listHasKeyboard: false), .engage, "pinned \(state.isPinned)")
        }
    }

    func testHoldingTheKeyboardTheShortcutIsAnEscape() {
        for state in open {
            XCTAssertEqual(SidebarKeyboard.onShortcut(state: state, listHasKeyboard: true), .escape, "pinned \(state.isPinned)")
        }
    }
}
