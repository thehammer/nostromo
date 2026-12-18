// NostromoKit — DaemonStoreFocusPRTests.swift
//
// `DaemonStore.focusPR(host:tag:)`: the PR under review for a focus, read from the paired machine's
// table or a satellite's, never the other's, even when the tags are equal.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
private final class FocusPRFakeTransport: DaemonTransport {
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
private func letMainLoopTurn() async {
    for _ in 0..<3 {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            RunLoop.main.perform { continuation.resume() }
        }
    }
}

@MainActor
final class DaemonStoreFocusPRTests: XCTestCase {

    private func currentPR(_ repo: String, _ number: Int) -> String {
        #"{"pr_number":\#(number),"repo":"\#(repo)","title":"t","author":"a","url":"https://github.com/\#(repo)/pull/\#(number)","diff":"","stale":false,"ci_checks":[],"additions":1,"deletions":1,"changed_files":1,"head_sha":"abc","diff_too_large":false}"#
    }

    private func perriFrame(host: String?, tag: String, current: String) -> String {
        let hostKey = host.map { #","host":"\#($0)""# } ?? ""
        return #"{"type":"perri_state"\#(hostKey),"tag":"\#(tag)","queue":[],"current":\#(current)}"#
    }

    private func deliver(_ json: String, via transport: FocusPRFakeTransport) async {
        transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await letMainLoopTurn()
    }

    func testEachSideReturnsItsOwnPRForTheSameTag() async throws {
        let transport = FocusPRFakeTransport()
        let suite = "DaemonStoreFocusPRTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let store = DaemonStore(client: transport, cache: nil, scopeDefaults: defaults)
        await letMainLoopTurn()
        transport.connectedSubject.send(true)
        await letMainLoopTurn()

        await deliver(#"{"type":"hosts","hosts":[{"name":"kobe","egress":"personal"}]}"#, via: transport)
        await deliver(perriFrame(host: nil, tag: "t", current: currentPR("o/primary", 1)), via: transport)
        await deliver(perriFrame(host: "kobe", tag: "t", current: currentPR("o/satellite", 2)), via: transport)

        XCTAssertEqual(store.focusPR(host: nil, tag: "t")?.prNumber, 1)
        XCTAssertEqual(store.focusPR(host: nil, tag: "t")?.repo, "o/primary")
        XCTAssertEqual(store.focusPR(host: "kobe", tag: "t")?.prNumber, 2)
        XCTAssertEqual(store.focusPR(host: "kobe", tag: "t")?.repo, "o/satellite")
    }

    func testAnUnknownHostOrTagHasNoPR() async throws {
        let transport = FocusPRFakeTransport()
        let suite = "DaemonStoreFocusPRTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let store = DaemonStore(client: transport, cache: nil, scopeDefaults: defaults)
        await letMainLoopTurn()
        XCTAssertNil(store.focusPR(host: "nowhere", tag: "t"))
        XCTAssertNil(store.focusPR(host: nil, tag: "t"))
    }
}
