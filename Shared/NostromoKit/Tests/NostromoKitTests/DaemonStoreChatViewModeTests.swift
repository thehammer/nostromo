// NostromoKit — DaemonStoreChatViewModeTests.swift
//
// How the hosted chat draws a turn (Focus folds the activity away, All activity draws every call) is one
// choice per device. What these guard:
//   * a new store starts on Focus and writes nothing;
//   * choosing a mode publishes it and keeps it under "nostromo.chatViewMode" in the injected defaults;
//     a new store on the same defaults starts in the stored mode;
//   * an unreadable stored value starts on Focus;
//   * `wipeAll()` (un-pair) returns to Focus and removes the key, alongside what it already resets.

import XCTest
import Combine
@testable import NostromoKit

// MARK: - Fake transport

@MainActor
private final class FakeDaemonTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let stateSubject = CurrentValueSubject<ConnectionState, Never>(.connecting)
    let frames = PassthroughSubject<HostedServerMsg, Never>()

    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> { stateSubject.eraseToAnyPublisher() }

    func start() {}
    func stop() {}
    func send(_ msg: some Encodable) {}
}

@MainActor
final class DaemonStoreChatViewModeTests: XCTestCase {

    private let key = "nostromo.chatViewMode"
    private var defaults: UserDefaults!

    override func setUpWithError() throws {
        let suite = UUID().uuidString
        defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock {
            UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite)
        }
    }

    private func makeStore() -> DaemonStore {
        DaemonStore(client: FakeDaemonTransport(), cache: nil, scopeDefaults: defaults)
    }

    func testANewStoreStartsOnFocusAndWritesNothingToTheDefaults() {
        let store = makeStore()

        XCTAssertEqual(store.chatViewMode, .focus)
        XCTAssertNil(defaults.object(forKey: key))
    }

    func testSelectingAModePublishesItAndKeepsItUnderTheStableKey() {
        let store = makeStore()
        var seen: [TranscriptViewMode] = []
        let cancellable = store.$chatViewMode.sink { seen.append($0) }
        defer { cancellable.cancel() }

        store.selectChatViewMode(.allActivity)
        XCTAssertEqual(store.chatViewMode, .allActivity)
        XCTAssertEqual(defaults.string(forKey: key), TranscriptViewMode.allActivity.rawValue)

        store.selectChatViewMode(.focus)
        XCTAssertEqual(store.chatViewMode, .focus)
        XCTAssertEqual(defaults.string(forKey: key), TranscriptViewMode.focus.rawValue)

        XCTAssertEqual(seen, [.focus, .allActivity, .focus], "Each choice is published")
    }

    func testANewStoreOnTheSameDefaultsStartsInTheStoredMode() {
        for mode in [TranscriptViewMode.allActivity, .focus] {
            makeStore().selectChatViewMode(mode)

            XCTAssertEqual(makeStore().chatViewMode, mode, "A new store reads \(mode) back")
        }
    }

    func testAnUnreadableStoredValueStartsOnFocus() {
        defaults.set("sideways", forKey: key)
        XCTAssertEqual(makeStore().chatViewMode, .focus)

        defaults.set(42, forKey: key)
        XCTAssertEqual(makeStore().chatViewMode, .focus)
    }

    func testWipeAllReturnsToFocusAndRemovesTheKeyAndStillResetsTheScope() {
        let store = makeStore()
        store.selectScope(.host("kobe"))
        store.selectChatViewMode(.allActivity)
        XCTAssertNotNil(defaults.string(forKey: key))
        XCTAssertNotNil(defaults.string(forKey: DaemonStore.scopeDefaultsKey))

        store.wipeAll()

        XCTAssertEqual(store.chatViewMode, .focus)
        XCTAssertNil(defaults.object(forKey: key), "The stored mode goes with the pairing")
        XCTAssertEqual(store.scopeSelection, .all)
        XCTAssertNil(defaults.object(forKey: DaemonStore.scopeDefaultsKey))
        XCTAssertEqual(makeStore().chatViewMode, .focus, "A relaunch after the wipe starts on Focus")
    }
}
