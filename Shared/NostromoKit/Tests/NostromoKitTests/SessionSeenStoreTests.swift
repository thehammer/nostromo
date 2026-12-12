// NostromoKit — SessionSeenStoreTests.swift
//
// The phone's seen marks: persistence, the 200-entry bound, pruning per host, malformed data.

import XCTest
@testable import NostromoKit

final class SessionSeenStoreTests: XCTestCase {
    private var suite = ""
    private var defaults: UserDefaults!

    override func setUp() {
        super.setUp()
        suite = UUID().uuidString
        defaults = UserDefaults(suiteName: suite)!
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        super.tearDown()
    }

    private func marks(_ n: UInt64) -> FocusSeenMarks {
        FocusSeenMarks(epoch: "e", turns: n, messages: n, problems: n)
    }

    private func key(_ tag: String, host: String = "") -> SessionKey { SessionKey(host: host, tag: tag) }

    func testRoundTripThroughAFreshInstance() {
        let store = SessionSeenStore(defaults: defaults)
        store.save(marks(3), for: key("a"))
        store.save(marks(4), for: key("a", host: "studio"))
        let fresh = SessionSeenStore(defaults: defaults)
        XCTAssertEqual(fresh.marks(for: key("a")), marks(3))
        XCTAssertEqual(fresh.marks(for: key("a", host: "studio")), marks(4))
        XCTAssertNil(fresh.marks(for: key("b")))
    }

    func testSavingPastCapacityDropsTheLeastRecentlySaved() {
        let store = SessionSeenStore(defaults: defaults)
        for i in 0...SessionSeenStore.capacity { store.save(marks(UInt64(i)), for: key("t\(i)")) }
        XCTAssertEqual(store.keys.count, SessionSeenStore.capacity)
        XCTAssertNil(store.marks(for: key("t0")))
        XCTAssertNotNil(store.marks(for: key("t1")))
    }

    func testResavingAnOldKeyProtectsIt() {
        let store = SessionSeenStore(defaults: defaults)
        for i in 0..<SessionSeenStore.capacity { store.save(marks(UInt64(i)), for: key("t\(i)")) }
        store.save(marks(99), for: key("t0"))
        store.save(marks(1), for: key("extra"))
        XCTAssertNotNil(store.marks(for: key("t0")))
        XCTAssertNil(store.marks(for: key("t1")))
    }

    func testAReadIsNotAUse() {
        let store = SessionSeenStore(defaults: defaults)
        for i in 0..<SessionSeenStore.capacity { store.save(marks(UInt64(i)), for: key("t\(i)")) }
        _ = store.marks(for: key("t0"))
        store.save(marks(1), for: key("extra"))
        XCTAssertNil(store.marks(for: key("t0")))
    }

    func testOrderSurvivesARelaunch() {
        let store = SessionSeenStore(defaults: defaults)
        for i in 0..<SessionSeenStore.capacity { store.save(marks(UInt64(i)), for: key("t\(i)")) }
        let fresh = SessionSeenStore(defaults: defaults)
        fresh.save(marks(1), for: key("extra"))
        XCTAssertNil(fresh.marks(for: key("t0")))
        XCTAssertNotNil(fresh.marks(for: key("t1")))
    }

    func testMalformedDataLoadsEmpty() {
        defaults.set(Data("not json".utf8), forKey: SessionSeenStore.defaultsKey)
        XCTAssertTrue(SessionSeenStore(defaults: defaults).keys.isEmpty)
        defaults.set("a string, not data", forKey: SessionSeenStore.defaultsKey)
        XCTAssertTrue(SessionSeenStore(defaults: defaults).keys.isEmpty)
    }

    func testAnEntryWithAFieldMissingIsSkipped() {
        let json = #"{"next":2,"entries":[{"host":"","tag":"bad","epoch":"e","turns":1,"messages":1,"order":0},"#
            + #"{"host":"","tag":"good","epoch":"e","turns":1,"messages":2,"problems":0,"order":1}]}"#
        defaults.set(Data(json.utf8), forKey: SessionSeenStore.defaultsKey)
        let store = SessionSeenStore(defaults: defaults)
        XCTAssertEqual(store.keys, [key("good")])
        XCTAssertEqual(store.marks(for: key("good"))?.messages, 2)
    }

    func testAnOversizeStoredArrayIsTrimmedOnLoad() {
        let total = SessionSeenStore.capacity + 5
        let entries = (0..<total).map {
            #"{"host":"","tag":"t\#($0)","epoch":"e","turns":1,"messages":1,"problems":1,"order":\#($0)}"#
        }
        defaults.set(Data(#"{"next":\#(total),"entries":[\#(entries.joined(separator: ","))]}"#.utf8),
                     forKey: SessionSeenStore.defaultsKey)
        let store = SessionSeenStore(defaults: defaults)
        XCTAssertEqual(store.keys.count, SessionSeenStore.capacity)
        XCTAssertNil(store.marks(for: key("t0")))
        XCTAssertNotNil(store.marks(for: key("t\(total - 1)")))
    }

    func testPruneTouchesOnlyThatHost() {
        let store = SessionSeenStore(defaults: defaults)
        store.save(marks(1), for: key("a"))
        store.save(marks(1), for: key("b"))
        store.save(marks(1), for: key("a", host: "studio"))
        store.prune(host: "", keeping: ["a"])
        XCTAssertEqual(store.keys, [key("a"), key("a", host: "studio")])
        XCTAssertEqual(SessionSeenStore(defaults: defaults).keys, store.keys)
    }

    func testForgetDropsOneKey() {
        let store = SessionSeenStore(defaults: defaults)
        store.save(marks(1), for: key("a"))
        store.save(marks(1), for: key("b"))
        store.forget(key("a"))
        XCTAssertEqual(SessionSeenStore(defaults: defaults).keys, [key("b")])
    }

    func testRemoveAllRemovesTheDefaultsKey() {
        let store = SessionSeenStore(defaults: defaults)
        store.save(marks(1), for: key("a"))
        XCTAssertNotNil(defaults.data(forKey: SessionSeenStore.defaultsKey))
        store.removeAll()
        XCTAssertNil(defaults.object(forKey: SessionSeenStore.defaultsKey))
        XCTAssertTrue(store.keys.isEmpty)
    }
}
