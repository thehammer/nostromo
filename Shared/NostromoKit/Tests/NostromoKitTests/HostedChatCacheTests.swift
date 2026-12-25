// NostromoKit — HostedChatCacheTests.swift
//
// The phone's copy of the last few hosted conversations it opened (read-only hosted chat, slice 2),
// so a focus opens at once, marked "Not current", instead of blank. What these guard:
//   * the policy: the 5 most recently OPENED focuses, each for 24 h since it was last opened (an
//     injected clock moves time), and `defaultPolicy` says exactly that;
//   * an expired entry is gone from the file, not just from memory;
//   * `remove()` deletes from disk at once, `wipe()` deletes the file and a pending debounced write
//     cannot bring it back;
//   * one entry never exceeds 512 KiB encoded: the oldest turns go first;
//   * the chat's tool input and output text, which are on disk here, leave the disk with the entry:
//     after `wipe()`, `DaemonStore.wipeAll()`, expiry and a `stays_on_host` refusal the raw file bytes
//     no longer hold them;
//   * `ContentCache` still takes no transcript frame: the two caches stay apart.
//
// FileProtectionType.complete is iOS-only and is asserted by the hosted L5 test, not here.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class HostedChatCacheTests: XCTestCase {

    private let marker = "CACHED-TOOL-OUTPUT"

    private var directory: URL!
    private var url: URL { directory.appendingPathComponent("chat-cache.json") }
    private var defaults: UserDefaults!

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("HostedChatCacheTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let suite = "HostedChatCacheTests-\(UUID().uuidString)"
        defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        let dir = directory!
        addTeardownBlock {
            try? FileManager.default.removeItem(at: dir)
            UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite)
        }
    }

    // MARK: Helpers

    private func makeCache(clock: ChatTestClock, policy: HostedChatCache.Policy = HostedChatCache.defaultPolicy,
                           debounce: TimeInterval = 60) -> HostedChatCache {
        HostedChatCache(url: url, policy: policy, debounce: debounce, now: clock.now)
    }

    private func turn(_ id: String, text: String = "hello") -> DaemonTurn {
        DaemonTurn(id: id, userInput: "go", timestamp: nil, blocks: [.text(text)], isComplete: true)
    }

    /// A turn holding a tool call's input and the tool's output, both carrying `text`.
    private func toolTurn(_ id: String = "t1", text: String) -> DaemonTurn {
        DaemonTurn(
            id: id, userInput: "run it", timestamp: nil,
            blocks: [
                .toolCall(toolName: "Bash", inputSummary: "echo", inputFull: "{\"command\":\"echo \(text)\"}",
                          meta: DaemonToolMeta(toolUseId: "u1")),
                .toolResult(content: "\(text)\nand more", isError: false, meta: DaemonToolMeta(toolUseId: "u1")),
            ],
            isComplete: true)
    }

    /// Stores and waits until it is on disk (the write is otherwise debounced). The wait also
    /// guarantees the cache has read the clock before the test moves it.
    private func put(_ cache: HostedChatCache, _ host: String, _ tag: String, _ turns: [DaemonTurn]) {
        cache.store(host: host, tag: tag, turns: turns)
        cache.flush()
    }

    private func reopened(_ clock: ChatTestClock, policy: HostedChatCache.Policy = HostedChatCache.defaultPolicy)
        -> HostedChatCache {
        makeCache(clock: clock, policy: policy)
    }

    private var fileExists: Bool { FileManager.default.fileExists(atPath: url.path) }

    /// The raw bytes on disk, or empty when there is no file.
    private func rawBytes() -> Data { (try? Data(contentsOf: url)) ?? Data() }

    private func fileHolds(_ text: String) -> Bool {
        rawBytes().range(of: Data(text.utf8)) != nil
    }

    private func pump() async {
        for _ in 0..<3 {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                RunLoop.main.perform { continuation.resume() }
            }
        }
    }

    // MARK: - Policy

    func testTheDefaultPolicyIsFiveFocusesForTwentyFourHours() {
        XCTAssertEqual(HostedChatCache.defaultPolicy, HostedChatCache.Policy(maxFocuses: 5, maxAge: 86_400))
        XCTAssertEqual(HostedChatCache.maxEntryBytes, 512 * 1024)
    }

    // MARK: - Round trip

    func testAStoredChatIsLoadedBackByANewCacheAfterAFlush() throws {
        let clock = ChatTestClock()
        put(makeCache(clock: clock), "studio", "cody-1", [turn("t1"), turn("t2")])

        let entry = try XCTUnwrap(reopened(clock).load(host: "studio", tag: "cody-1"))

        XCTAssertEqual(entry.host, "studio")
        XCTAssertEqual(entry.tag, "cody-1")
        XCTAssertEqual(entry.turns.map(\.id), ["t1", "t2"])
        XCTAssertEqual(entry.savedAt, clock.date)
    }

    func testTheSameTagOnTwoHostsIsTwoEntries() throws {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [turn("s1")])
        put(cache, "sendai", "cody-1", [turn("n1")])

        let fresh = reopened(clock)

        XCTAssertEqual(fresh.load(host: "studio", tag: "cody-1")?.turns.map(\.id), ["s1"])
        XCTAssertEqual(fresh.load(host: "sendai", tag: "cody-1")?.turns.map(\.id), ["n1"])
        XCTAssertNil(fresh.load(host: "kobe", tag: "cody-1"))
        XCTAssertNil(fresh.load(host: "studio", tag: "cody-2"))
    }

    func testThereIsNothingToLoadBeforeAnythingIsWrittenAndAnUnreadableFileLoadsAsNothing() throws {
        let clock = ChatTestClock()
        XCTAssertNil(makeCache(clock: clock).load(host: "studio", tag: "cody-1"))

        try Data("not json".utf8).write(to: url)
        let cache = makeCache(clock: clock)
        XCTAssertNil(cache.load(host: "studio", tag: "cody-1"))
        put(cache, "studio", "cody-1", [turn("t1")])
        XCTAssertNotNil(reopened(clock).load(host: "studio", tag: "cody-1"), "a bad file does not stop the cache working")
    }

    func testMarkingAChatThatIsNotCachedOpenedDoesNothing() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)

        cache.markOpened(host: "studio", tag: "nope")
        cache.flush()

        XCTAssertFalse(fileExists)
        XCTAssertNil(cache.load(host: "studio", tag: "nope"))
    }

    // MARK: - The five most recently opened

    func testOnlyTheFiveMostRecentlyOpenedFocusesAreKept() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        for n in 1...7 {
            put(cache, "studio", "f\(n)", [turn("t\(n)")])
            clock.advance(1)
        }

        let fresh = reopened(clock)

        XCTAssertNil(fresh.load(host: "studio", tag: "f1"))
        XCTAssertNil(fresh.load(host: "studio", tag: "f2"))
        for n in 3...7 { XCTAssertNotNil(fresh.load(host: "studio", tag: "f\(n)"), "f\(n) stays") }
    }

    func testRecentlyOpenedMeansOpenedNotFirstStored() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        for n in 1...5 {
            put(cache, "studio", "f\(n)", [turn("t\(n)")])
            clock.advance(1)
        }
        cache.markOpened(host: "studio", tag: "f1")
        cache.flush()
        clock.advance(1)

        put(cache, "studio", "f6", [turn("t6")])

        let fresh = reopened(clock)
        XCTAssertNotNil(fresh.load(host: "studio", tag: "f1"), "f1 was opened again, so it is the newest but one")
        XCTAssertNil(fresh.load(host: "studio", tag: "f2"), "f2 is now the one opened longest ago")
        for tag in ["f3", "f4", "f5", "f6"] { XCTAssertNotNil(fresh.load(host: "studio", tag: tag), tag) }
    }

    func testThePolicyIsWhatTheCacheWasGiven() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock, policy: .init(maxFocuses: 2, maxAge: 86_400))
        for n in 1...3 {
            put(cache, "studio", "f\(n)", [turn("t\(n)")])
            clock.advance(1)
        }

        let fresh = reopened(clock, policy: .init(maxFocuses: 2, maxAge: 86_400))

        XCTAssertNil(fresh.load(host: "studio", tag: "f1"))
        XCTAssertNotNil(fresh.load(host: "studio", tag: "f2"))
        XCTAssertNotNil(fresh.load(host: "studio", tag: "f3"))
    }

    // MARK: - Expiry

    func testAnEntryIsKeptJustUnderTwentyFourHoursAfterItWasLastOpened() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [toolTurn(text: marker)])

        clock.advance(24 * 3600 - 1)

        XCTAssertNotNil(cache.load(host: "studio", tag: "cody-1"))
    }

    func testAnEntryIsDroppedTwentyFourHoursAndASecondAfterItWasLastOpenedAndTheFileLosesIt() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [toolTurn(text: marker)])
        clock.advance(2 * 3600)
        put(cache, "studio", "other", [toolTurn("o1", text: "OTHER-FOCUS-TEXT")])
        XCTAssertTrue(fileHolds(marker), "sanity: the entry is on disk")

        clock.advance(22 * 3600 + 1)   // cody-1: 24 h and a second since opened; other: 22 h and a second
        XCTAssertNil(cache.load(host: "studio", tag: "cody-1"))

        XCTAssertFalse(fileHolds(marker), "the expired entry is gone from the file")
        XCTAssertTrue(fileHolds("OTHER-FOCUS-TEXT"), "an entry that is not expired stays")
        XCTAssertNil(reopened(clock).load(host: "studio", tag: "cody-1"))
    }

    func testOpeningAChatRestartsItsTwentyFourHours() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [turn("t1")])

        clock.advance(20 * 3600)
        cache.markOpened(host: "studio", tag: "cody-1")
        cache.flush()
        clock.advance(20 * 3600)

        XCTAssertNotNil(cache.load(host: "studio", tag: "cody-1"), "40 h after saving, 20 h after last opened")
    }

    func testALaterWritePrunesAnExpiredEntryFromTheFileWithoutAnyoneLoadingIt() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "old", [toolTurn(text: marker)])

        clock.advance(24 * 3600 + 1)
        put(cache, "studio", "new", [turn("t2")])

        XCTAssertFalse(fileHolds(marker))
        XCTAssertNotNil(reopened(clock).load(host: "studio", tag: "new"))
    }

    // MARK: - Remove and wipe

    func testRemoveDeletesTheEntryFromDiskAtOnce() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [toolTurn(text: marker)])
        put(cache, "studio", "other", [toolTurn("o1", text: "OTHER-FOCUS-TEXT")])

        cache.remove(host: "studio", tag: "cody-1")

        XCTAssertFalse(fileHolds(marker), "no flush needed: it is off the disk when remove returns")
        XCTAssertTrue(fileHolds("OTHER-FOCUS-TEXT"))
        XCTAssertNil(cache.load(host: "studio", tag: "cody-1"))
    }

    func testRemovingTheLastEntryLeavesNoFile() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [toolTurn(text: marker)])

        cache.remove(host: "studio", tag: "cody-1")

        XCTAssertFalse(fileExists)
    }

    func testWipeDeletesTheFileAndTheToolTextWithIt() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [toolTurn(text: marker)])
        XCTAssertTrue(fileHolds(marker), "sanity: the text is on disk")

        cache.wipe()

        XCTAssertFalse(fileExists)
        XCTAssertFalse(fileHolds(marker))
        XCTAssertNil(cache.load(host: "studio", tag: "cody-1"))
        XCTAssertNil(reopened(clock).load(host: "studio", tag: "cody-1"))
    }

    func testAPendingDebouncedWriteCannotBringAWipedFileBack() async throws {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock, debounce: 0.05)
        cache.store(host: "studio", tag: "cody-1", turns: [toolTurn(text: marker)])   // a write is now pending

        cache.wipe()
        try await Task.sleep(nanoseconds: 400_000_000)

        XCTAssertFalse(fileExists, "the write that was waiting did not happen")
        XCTAssertFalse(fileHolds(marker))
        XCTAssertNil(cache.load(host: "studio", tag: "cody-1"))
    }

    func testAWipeWithAWriteAlreadyOnDiskAndAnotherPendingLeavesNothingAfterTheDebounceWouldHaveFired() async throws {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock, debounce: 0.05)
        put(cache, "studio", "cody-1", [toolTurn(text: marker)])
        cache.store(host: "studio", tag: "cody-1", turns: [toolTurn("t2", text: marker)])

        cache.wipe()
        try await Task.sleep(nanoseconds: 400_000_000)
        cache.flush()

        XCTAssertFalse(fileExists)
        XCTAssertFalse(fileHolds(marker))
    }

    func testAChatStoredAfterAWipeIsKeptAgain() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [turn("t1")])
        cache.wipe()

        put(cache, "studio", "cody-1", [turn("t2")])

        XCTAssertEqual(reopened(clock).load(host: "studio", tag: "cody-1")?.turns.map(\.id), ["t2"])
    }

    // MARK: - Entry size

    func testAnOversizedEntryDropsItsOldestTurnsToFitFiveHundredTwelveKiB() throws {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        let big = String(repeating: "x", count: 100_000)
        let turns = (0..<12).map { turn("t\($0)", text: big) }

        put(cache, "studio", "cody-1", turns)

        let entry = try XCTUnwrap(reopened(clock).load(host: "studio", tag: "cody-1"))
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        XCTAssertLessThanOrEqual(try encoder.encode(entry).count, 512 * 1024)
        XCTAssertFalse(entry.turns.isEmpty, "the newest turns still fit")
        XCTAssertLessThan(entry.turns.count, 12)
        XCTAssertEqual(entry.turns.last?.id, "t11", "the newest turn is the one kept")
        XCTAssertEqual(entry.turns.map(\.id), (0..<12).map { "t\($0)" }.suffix(entry.turns.count).map { $0 },
                       "what is kept is the newest run of turns, in order")
    }

    func testAnEntryThatFitsIsKeptWhole() throws {
        let clock = ChatTestClock()
        put(makeCache(clock: clock), "studio", "cody-1", (0..<20).map { turn("t\($0)") })

        let entry = try XCTUnwrap(reopened(clock).load(host: "studio", tag: "cody-1"))

        XCTAssertEqual(entry.turns.count, 20)
    }

    // MARK: - The tool text leaves the disk with the entry

    func testTheToolInputAndOutputTextIsOnDiskWhileTheEntryIsKept() {
        let clock = ChatTestClock()
        put(makeCache(clock: clock), "studio", "cody-1", [toolTurn(text: marker)])

        XCTAssertTrue(fileHolds("echo \(marker)"), "the call's full input")
        XCTAssertTrue(fileHolds("and more"), "the result's output")
    }

    func testTheToolTextIsAbsentFromTheFileAfterWipe() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [toolTurn(text: marker)])
        XCTAssertTrue(fileHolds(marker))

        cache.wipe()

        XCTAssertFalse(fileHolds(marker))
    }

    func testTheToolTextIsAbsentFromTheFileAfterExpiry() {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        put(cache, "studio", "cody-1", [toolTurn(text: marker)])
        XCTAssertTrue(fileHolds(marker))

        clock.advance(24 * 3600 + 1)
        _ = cache.load(host: "studio", tag: "cody-1")

        XCTAssertFalse(fileHolds(marker))
    }

    func testTheToolTextIsAbsentFromTheFileAfterAStaysOnHostRefusal() async {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        let transport = ChatFakeTransport()
        let store = HostedChatStore(host: "studio", tag: "cody-1", client: transport, cache: cache,
                                    now: clock.now, schedule: { _, _ in AnyCancellable {} },
                                    layoutExecutor: .inline)
        store.open()
        let snapshot = ChatFrames.snapshot(turns: [
            ChatFrames.turn("t1", blocks: [
                ChatFrames.toolCall(id: "u1", input: "echo \(marker)"),
                ChatFrames.toolResult(id: "u1", content: "\(marker) out"),
            ]),
        ])
        transport.frames.send(ServerMsg.decodeHosted(from: Data(snapshot.utf8)))
        await pump()
        cache.flush()
        XCTAssertTrue(fileHolds(marker), "sanity: the chat's tool text reached the disk")

        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.refused(reason: "stays_on_host").utf8)))
        await pump()

        XCTAssertFalse(fileHolds(marker))
        XCTAssertEqual(store.phase, .staysOnHost(nil))
        for message in transport.sent {
            XCTAssertTrue(["session_attach", "session_detach"].contains(message["type"] as? String ?? ""))
            XCTAssertEqual(message["host"] as? String, "studio")
        }
    }

    // MARK: - DaemonStore.wipeAll

    private func makeAttachedChat(chatCache: HostedChatCache) async
        -> (store: DaemonStore, chat: HostedChatStore, transport: ChatFakeTransport) {
        let transport = ChatFakeTransport()
        let store = DaemonStore(client: transport, cache: nil, chatCache: chatCache, scopeDefaults: defaults)
        await pump()
        transport.connectedSubject.send(true)
        await pump()
        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.hosts(["studio"]).utf8)))
        await pump()
        let chat = store.hostedChatStore(host: "studio", tag: "cody-1")
        chat.open()
        let snapshot = ChatFrames.snapshot(turns: [
            ChatFrames.turn("t1", blocks: [
                ChatFrames.toolCall(id: "u1", input: "echo \(marker)"),
                ChatFrames.toolResult(id: "u1", content: "\(marker) out"),
            ]),
        ])
        transport.frames.send(ServerMsg.decodeHosted(from: Data(snapshot.utf8)))
        await pump()
        chatCache.flush()
        return (store, chat, transport)
    }

    func testWipeAllRemovesTheChatFileAndShutsTheAttachedChat() async {
        let clock = ChatTestClock()
        let chatCache = makeCache(clock: clock)
        let (store, chat, transport) = await makeAttachedChat(chatCache: chatCache)
        XCTAssertTrue(fileHolds(marker), "sanity: the chat is cached on disk")
        XCTAssertEqual(chat.phase, .live)

        store.wipeAll()
        await pump()

        XCTAssertFalse(fileExists, "the chat file is deleted")
        XCTAssertFalse(fileHolds(marker))
        XCTAssertEqual(transport.sends("session_detach").count, 1, "the attached chat was detached")
        XCTAssertEqual(transport.sends("session_detach").first?["host"] as? String, "studio")

        let late = ChatFrames.snapshot(turns: [ChatFrames.turn("t9", blocks: [ChatFrames.text(marker)])])
        transport.frames.send(ServerMsg.decodeHosted(from: Data(late.utf8)))
        await pump()
        chatCache.flush()
        XCTAssertFalse(fileHolds(marker), "a frame in flight afterwards does not bring it back")
        XCTAssertFalse(fileExists)
        XCTAssertNil(reopened(clock).load(host: "studio", tag: "cody-1"))
    }

    func testWipeAllWithNoChatOpenStillRemovesTheChatFile() async {
        let clock = ChatTestClock()
        let chatCache = makeCache(clock: clock)
        put(chatCache, "studio", "cody-1", [toolTurn(text: marker)])
        let transport = ChatFakeTransport()
        let store = DaemonStore(client: transport, cache: nil, chatCache: chatCache, scopeDefaults: defaults)
        await pump()

        store.wipeAll()

        XCTAssertFalse(fileExists)
        XCTAssertFalse(fileHolds(marker))
    }

    func testAChatTheStoreHandsOutAfterAWipeIsNotTheOneThatWasShut() async {
        let clock = ChatTestClock()
        let (store, chat, _) = await makeAttachedChat(chatCache: makeCache(clock: clock))

        store.wipeAll()
        await pump()

        XCTAssertFalse(store.hostedChatStore(host: "studio", tag: "cody-1") === chat)
    }

    // MARK: - ContentCache stays apart

    func testTheContentCacheAllowListHasNoTranscriptFrames() {
        for type in ["session_turns", "session_turn_delta", "session_turn_origin"] {
            XCTAssertFalse(ContentCache.cachedTypes.contains(type), "\(type) must never be allow-listed")
            XCTAssertFalse(ContentCache.hostedOnlyTypes.contains(type), "\(type) must never be allow-listed")
        }
    }

    func testTheContentCacheWritesNothingWhenHandedATranscriptFrame() {
        let contentURL = directory.appendingPathComponent("content-cache.json")
        let content = ContentCache(url: contentURL, debounce: 60, now: { Date(timeIntervalSince1970: 1_800_000_000) })
        let frames = [
            ChatFrames.snapshot(turns: [ChatFrames.turn("t1", blocks: [ChatFrames.text(marker)])]),
            ChatFrames.turnStarted(turn: ChatFrames.turn("t2", input: marker, complete: false)),
            ChatFrames.origin(turnId: "t2", command: marker),
        ]

        for frame in frames {
            content.record(host: "studio", raw: Data(frame.utf8))
            content.record(host: nil, raw: Data(frame.utf8))
        }
        content.flush()

        let onDisk = (try? Data(contentsOf: contentURL)) ?? Data()
        XCTAssertNil(onDisk.range(of: Data(marker.utf8)), "no transcript text reached the content cache")
        XCTAssertNil(content.load()?.frames.first { $0.type.hasPrefix("session_turn") })
    }

    // MARK: - Expiry without a load

    func testPruneExpiredRemovesAnExpiredEntryFromTheFileWithoutAnyLoad() {
        let clock = ChatTestClock()
        put(makeCache(clock: clock), "studio", "cody-1", [toolTurn(text: marker)])
        XCTAssertTrue(fileHolds(marker), "sanity: the entry is on disk")

        clock.advance(24 * 3600 + 1)
        makeCache(clock: clock).pruneExpired()

        XCTAssertFalse(fileHolds(marker), "the expired transcript is gone from the raw file")
    }

    func testJustConstructingACacheAndLoadingAnotherChatAlsoDropsExpiredBytes() {
        let clock = ChatTestClock()
        put(makeCache(clock: clock), "studio", "cody-1", [toolTurn(text: marker)])

        clock.advance(24 * 3600 + 1)
        let fresh = makeCache(clock: clock)
        XCTAssertNil(fresh.load(host: "kobe", tag: "never-cached"))

        XCTAssertFalse(fileHolds(marker), "the first read sweeps expired entries off disk")
    }

    func testPruneExpiredKeepsEntriesThatAreNotExpired() {
        let clock = ChatTestClock()
        put(makeCache(clock: clock), "studio", "cody-1", [toolTurn(text: marker)])

        clock.advance(24 * 3600 - 1)
        let fresh = makeCache(clock: clock)
        fresh.pruneExpired()

        XCTAssertTrue(fileHolds(marker))
        XCTAssertNotNil(fresh.load(host: "studio", tag: "cody-1"))
    }

    func testAnOversizedEntryIsTrimmedOnTheWriteNotOnEveryStore() throws {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        let big = String(repeating: "x", count: 100 * 1024)
        put(cache, "studio", "cody-1", (0..<8).map { turn("t\($0)", text: big) })

        let entry = try XCTUnwrap(reopened(clock).load(host: "studio", tag: "cody-1"))
        XCTAssertLessThan(entry.turns.count, 8)
        XCTAssertLessThanOrEqual(rawBytes().count, HostedChatCache.maxEntryBytes + 4096)
        XCTAssertEqual(entry.turns.last?.id, "t7", "the oldest turns go first")
    }
}
