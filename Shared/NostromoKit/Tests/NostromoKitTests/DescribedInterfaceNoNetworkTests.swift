// NostromoKit — DescribedInterfaceNoNetworkTests.swift
//
// E-4: hosting every golden interface, including the one whose values hold image and link syntax,
// makes no URL request.

#if os(macOS)
import XCTest
import SwiftUI
import AppKit
@testable import NostromoKit

private final class RecordingURLProtocol: URLProtocol {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var recorded: [String] = []

    static var requests: [String] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    static func reset() {
        lock.lock()
        recorded = []
        lock.unlock()
    }

    override class func canInit(with request: URLRequest) -> Bool {
        lock.lock()
        recorded.append(request.url?.absoluteString ?? "<nil>")
        lock.unlock()
        return false
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() { client?.urlProtocol(self, didFailWithError: URLError(.notConnectedToInternet)) }
    override func stopLoading() {}
}

@MainActor
final class DescribedInterfaceNoNetworkTests: XCTestCase {

    override func setUp() {
        RecordingURLProtocol.reset()
        URLProtocol.registerClass(RecordingURLProtocol.self)
    }

    override func tearDown() {
        URLProtocol.unregisterClass(RecordingURLProtocol.self)
    }

    func testHostingEveryFixtureMakesNoURLRequest() throws {
        let names = try DescribedFixtures.frameNames()
        XCTAssertEqual(names.count, 11)
        for name in names {
            let model = DescribedInterfaceModel()
            model.apply(try DescribedFixtures.payload(named: name))
            let host = NSHostingView(rootView: DescribedInterfaceView(model: model, metrics: .mac, fallback: { Text("fallback") }))
            host.frame = NSRect(x: 0, y: 0, width: 400, height: 2000)
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            XCTAssertEqual(model.errorCount, 0, name)
        }

        XCTAssertEqual(RecordingURLProtocol.requests, [])
    }

    func testTheRecorderSeesARequestWhenOneIsMade() {
        // Guards the guard: the protocol is consulted for a session built on the default configuration.
        let url = URL(string: "https://example.invalid/probe")!
        let done = expectation(description: "request finished")
        let session = URLSession(configuration: .default)
        session.dataTask(with: url) { _, _, _ in done.fulfill() }.resume()
        wait(for: [done], timeout: 10)
        // Registered classes are consulted for `URLSession.shared`-style defaults; if this platform
        // does not, the zero-request assertion above would be vacuous, so say so rather than pass quietly.
        XCTAssertTrue(RecordingURLProtocol.requests.contains(url.absoluteString),
                      "URLProtocol.registerClass does not see default-configuration sessions here")
    }
}
#endif
