// NostromoKit — TvTestSupport.swift
//
// Test support for the Apple TV pairing tests (docs/device-tv.md T1, T2, T8): the wire goldens
// (`tests/fixtures/tv/`, read by path), and a scripted `TvTransport` that records every request the
// TV would have sent. Nothing here asserts a behaviour of its own, and nothing touches the network.

import Foundation
import XCTest
@testable import NostromoKit

// MARK: - Goldens

enum TvFixtures {
    /// `tests/fixtures/tv/` at the repo root.
    static let dir: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoKitTests
        .deletingLastPathComponent()   // Tests
        .deletingLastPathComponent()   // NostromoKit
        .deletingLastPathComponent()   // Shared
        .deletingLastPathComponent()   // repo root
        .appendingPathComponent("tests/fixtures/tv")

    static func data(_ name: String) throws -> Data {
        try Data(contentsOf: dir.appendingPathComponent(name))
    }

    static func json(_ name: String) throws -> [String: Any] {
        try XCTUnwrap(try JSONSerialization.jsonObject(with: data(name)) as? [String: Any], "\(name) is not a JSON object")
    }

    static let pairStart = "pair-start-response.json"
    static let pollApproved = "pair-poll-approved.json"
    static let pollApprovedNoPin = "pair-poll-approved-no-pin.json"

    /// A second pair/start answer, for "New code".
    static let secondStart = Data(#"{"request_id":"pair_second00000","code":"654321","poll_secret":"c2Vjb25kLXBvbGwtc2VjcmV0LTMyLWJ5dGVzLTAwMDA","expires_at_ms":1795000600000}"#.utf8)
    static let pollPending = Data(#"{"state":"pending"}"#.utf8)
    static let pollDenied = Data(#"{"state":"denied"}"#.utf8)
    static let empty = Data("{}".utf8)

    static func errorBody(_ code: String) -> Data { Data(#"{"error":"\#(code)"}"#.utf8) }
}

// MARK: - A scripted transport

/// One suspended request a test can release later (a poll that is "in flight").
actor TvGate {
    private var isOpen = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        if isOpen { return }
        await withCheckedContinuation { waiters.append($0) }
    }

    func open() {
        isOpen = true
        let pending = waiters
        waiters = []
        pending.forEach { $0.resume() }
    }
}

/// Answers each request with the next scripted step and records it. Once the script is used up every
/// further request fails as `unreachable` (a TV that lost the network), so a loop never spins on a
/// stale answer.
final class FakeTvTransport: TvTransport, @unchecked Sendable {
    enum Step {
        case respond(TvResponse)
        case fail(TvTransportError)
    }

    private let lock = NSLock()
    private var script: [Step]
    private var _requests: [TvRequest] = []
    private var _hook: (@Sendable (TvRequest) async -> Void)?

    init(_ script: [Step] = []) { self.script = script }

    /// Every request, in the order it was sent.
    var requests: [TvRequest] { lock.withLock { _requests } }
    var paths: [String] { requests.map(\.path) }

    /// Runs after a request is recorded and before it is answered (to hold it in flight).
    var hook: (@Sendable (TvRequest) async -> Void)? {
        get { lock.withLock { _hook } }
        set { lock.withLock { _hook = newValue } }
    }

    func send(_ request: TvRequest) async throws -> TvResponse {
        let (step, hook): (Step?, (@Sendable (TvRequest) async -> Void)?) = lock.withLock {
            _requests.append(request)
            return (script.isEmpty ? nil : script.removeFirst(), _hook)
        }
        await hook?(request)
        switch step {
        case .respond(let response)?: return response
        case .fail(let error)?: throw error
        case nil: throw TvTransportError.unreachable
        }
    }
}

extension FakeTvTransport.Step {
    /// A `200` with `body`; `captured` is the key taken on first contact (a `pair/start`).
    static func ok(_ body: Data, captured: ServerPin? = nil) -> FakeTvTransport.Step {
        .respond(TvResponse(status: 200, body: body, capturedPin: captured))
    }

    /// An error status with T1's `{"error": code}` body.
    static func status(_ status: Int, _ code: String? = nil, retryAfter: Int? = nil) -> FakeTvTransport.Step {
        .respond(TvResponse(status: status, body: code.map(TvFixtures.errorBody) ?? Data(), retryAfter: retryAfter))
    }
}

// MARK: - Helpers

/// A JSON body as a dictionary, so key order does not matter.
func tvBodyObject(_ data: Data, file: StaticString = #filePath, line: UInt = #line) throws -> [String: Any] {
    try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any], "body is not a JSON object", file: file, line: line)
}

/// Asserts `body` throws exactly `expected`.
func assertThrowsTvError<T>(_ expected: TvApiError, _ body: () async throws -> T,
                            file: StaticString = #filePath, line: UInt = #line) async {
    do {
        _ = try await body()
        XCTFail("expected \(expected), but nothing was thrown", file: file, line: line)
    } catch {
        XCTAssertEqual(error as? TvApiError, expected, "threw \(error)", file: file, line: line)
    }
}
