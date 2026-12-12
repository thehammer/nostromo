// NostromoKit — WebSocketChannelTests.swift
//
// TL3: a pin means `wss://` with that pin, and nothing else; no pin means today's `ws://`. There is no
// way to build a pinned channel on `ws://`, for any host form (IPv4, bracketed or bare IPv6, `.local`).
// No socket is opened: channels are built and cancelled.

import XCTest
@testable import NostromoKit

final class WebSocketChannelTests: XCTestCase {

    private let hosts = ["10.0.0.5", "192.168.1.20", "127.0.0.1", "[::1]", "::1", "[fe80::1]", "fd00::1",
                         "kobe.local", "kobe"]
    private let ports: [UInt16] = [1, 47101, 65535]

    private func samplePin() throws -> ServerPin { try TLSFixtures.vectorPin() }

    // MARK: - The channel

    func testAPinnedChannelIsWssAndPinned() throws {
        let channel = try WebSocketChannel(host: "192.168.1.20", port: 47101, bearer: "tok", pin: try samplePin())
        defer { channel.cancel() }
        XCTAssertEqual(channel.url?.scheme, "wss")
        XCTAssertTrue(channel.isPinned)
    }

    func testAChannelWithoutAPinIsWsAndNotPinned() throws {
        let channel = try WebSocketChannel(host: "192.168.1.20", port: 47101, bearer: "tok", pin: nil)
        defer { channel.cancel() }
        XCTAssertEqual(channel.url?.scheme, "ws")
        XCTAssertFalse(channel.isPinned)
    }

    func testAPinnedPairingSocketIsWssToo() throws {
        let channel = try WebSocketChannel(host: "192.168.1.20", port: 47101, bearer: nil, pin: try samplePin())
        defer { channel.cancel() }
        XCTAssertEqual(channel.url?.scheme, "wss")
        XCTAssertTrue(channel.isPinned)
    }

    func testEveryPinnedChannelForEveryHostFormIsWss() throws {
        let pin = try samplePin()
        for host in hosts {
            for port in ports {
                for bearer in ["tok", nil] as [String?] {
                    let channel = try WebSocketChannel(host: host, port: port, bearer: bearer, pin: pin)
                    XCTAssertEqual(channel.url?.scheme, "wss", "\(host):\(port)")
                    XCTAssertTrue(channel.isPinned, "\(host):\(port)")
                    XCTAssertEqual(channel.url?.port, Int(port), "\(host):\(port)")
                    channel.cancel()
                }
            }
        }
    }

    func testTheTokenIsNeverInTheURLOfAPinnedChannel() throws {
        let secret = "tok_c2VjcmV0LXBpbm5lZA"
        let channel = try WebSocketChannel(host: "192.168.1.20", port: 47101, bearer: secret, pin: try samplePin())
        defer { channel.cancel() }
        XCTAssertFalse(channel.url?.absoluteString.contains(secret) ?? true)
    }

    func testAPinnedChannelToAnUnusableHostIsABadAddress() throws {
        let pin = try samplePin()
        for host in ["", "   ", "bad host", "a/b"] {
            XCTAssertThrowsError(try WebSocketChannel(host: host, port: 47101, bearer: "tok", pin: pin), host) {
                XCTAssertEqual($0 as? WebSocketChannel.BadAddress, WebSocketChannel.BadAddress(), host)
            }
        }
    }

    // MARK: - Endpoint: the scheme follows the pin

    func testTheEndpointSchemeFollowsThePinForEveryHostForm() throws {
        let pin = try samplePin()
        for host in hosts {
            for port in ports {
                let pinned = try XCTUnwrap(WebSocketChannel.Endpoint(host: host, port: port, pin: pin), host)
                XCTAssertEqual(pinned.url.scheme, "wss", "\(host):\(port)")
                XCTAssertEqual(pinned.pin, pin, "\(host):\(port)")

                let plain = try XCTUnwrap(WebSocketChannel.Endpoint(host: host, port: port, pin: nil), host)
                XCTAssertEqual(plain.url.scheme, "ws", "\(host):\(port)")
                XCTAssertNil(plain.pin, "\(host):\(port)")
            }
        }
    }

    func testThereIsNoPinnedEndpointOnWs() throws {
        let pins = [try samplePin(), try TLSFixtures.certPin(TLSFixtures.p256Other), try TLSFixtures.certPin(TLSFixtures.p256Expired)]
        for pin in pins {
            for host in hosts {
                for port in ports {
                    guard let endpoint = WebSocketChannel.Endpoint(host: host, port: port, pin: pin) else {
                        XCTFail("\(host) is usable"); continue
                    }
                    XCTAssertTrue(endpoint.pin == nil || endpoint.url.scheme == "wss",
                                  "a pinned endpoint on \(endpoint.url) would send a pinned credential in clear")
                    XCTAssertTrue(endpoint.url.scheme == "wss" || endpoint.pin == nil)
                }
            }
        }
    }

    func testAnIPv6EndpointKeepsItsBracketsOnWss() throws {
        let pin = try samplePin()
        XCTAssertEqual(WebSocketChannel.Endpoint(host: "[::1]", port: 47101, pin: pin)?.url.absoluteString, "wss://[::1]:47101/")
        XCTAssertEqual(WebSocketChannel.Endpoint(host: "::1", port: 47101, pin: pin)?.url.absoluteString, "wss://[::1]:47101/")
        XCTAssertEqual(WebSocketChannel.Endpoint(host: "10.0.0.5", port: 47101, pin: pin)?.url.absoluteString, "wss://10.0.0.5:47101/")
        XCTAssertEqual(WebSocketChannel.Endpoint(host: "kobe.local", port: 9000, pin: pin)?.url.absoluteString, "wss://kobe.local:9000/")
    }
}
