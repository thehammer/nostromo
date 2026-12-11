// NostromoKit — PinnedTransportsTests.swift
//
// TL3: a pinned credential is only ever used on `wss://` with its pin, by every transport that carries
// it: the pairing socket (`PairingClient`'s public initialiser takes a pin, so pairing is TLS only), the
// un-pairer, and the notification extension's one-shot fetch. Against a plaintext WebSocket server
// such a transport must not complete anything: the server sees no upgrade, no frame, no token. The
// extension uses the credential's CURRENT token (never a rotation's previous one), and the enricher
// hands the Keychain's credential through untouched.

import XCTest
@testable import NostromoKit

private let pinnedWelcome = #"{"type":"welcome","protocol_version":4,"daemon_pid":1,"features":["ws"]}"#
private let pinnedToken = "tok_UGlubmVkVHJhbnNwb3J0LWN1cnJlbnQ"
private let pinnedPrevious = "tok_UGlubmVkVHJhbnNwb3J0LXByZXZpb3Vz"

@MainActor
final class PinnedTransportsTests: XCTestCase {

    private var servers: [TestWebSocketServer] = []
    private var recorders: [RawTCPRecorder] = []
    private var captures: [RawUpgradeCapture] = []
    private var pairingClients: [PairingClient] = []

    override func tearDown() async throws {
        for client in pairingClients { client.close() }
        for server in servers { server.stop() }
        for recorder in recorders { recorder.stop() }
        for capture in captures { capture.stop() }
        pairingClients = []; servers = []; recorders = []; captures = []
        try await super.tearDown()
    }

    private func pin() throws -> ServerPin { try TLSFixtures.vectorPin() }

    private func pinnedCredential(previous: String? = nil) throws -> DeviceCredential {
        DeviceCredential(token: pinnedToken, deviceId: "dev-1", serverId: "srv-1", name: "Phone",
                         serverPin: try pin(), tokenSecured: true, previousToken: previous)
    }

    /// A plaintext WebSocket server that would welcome anyone and answer every verb.
    private func plaintextServer() async throws -> TestWebSocketServer {
        let server = try await TestWebSocketServer.start(onReady: { $0.send(pinnedWelcome) }, onText: { connection, text in
            switch wireType(text) {
            case "device_unpair_self": connection.send(#"{"type":"device_unpaired"}"#)
            case "push_detail": connection.send(#"{"type":"push_detail","item_ref":"item-1","waiting":true}"#)
            case "pair_check": connection.send(#"{"type":"pair_offer","server_id":"srv-1","challenge":"c"}"#)
            default: break
            }
        })
        servers.append(server)
        return server
    }

    private func assertNothingReached(_ server: TestWebSocketServer, _ label: String,
                                      file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(server.handshakes.isEmpty, "\(label): no WebSocket upgrade completed", file: file, line: line)
        XCTAssertTrue(server.connections.allSatisfy { $0.receivedTexts.isEmpty }, "\(label): no frame arrived",
                      file: file, line: line)
        XCTAssertFalse(server.handshakes.contains { $0.authorization != nil }, "\(label): no token", file: file, line: line)
    }

    // MARK: - Against a plaintext server, a pinned transport completes nothing

    func testThePushDetailTransportWithAPinnedCredentialNeverTalksToAPlaintextServer() async throws {
        let server = try await plaintextServer()
        let transport = WebSocketPushDetailTransport(host: "127.0.0.1", port: server.port, credential: try pinnedCredential())

        do {
            _ = try await withDeadline(8) { try await transport.request(itemRef: "item-1") }
            XCTFail("a pinned fetch must not succeed against a plaintext server")
        } catch {}

        assertNothingReached(server, "push detail")
    }

    func testTheUnpairerWithAPinnedCredentialNeverTalksToAPlaintextServer() async throws {
        let server = try await plaintextServer()

        let unpaired = await DeviceUnpairer.unpair(host: "127.0.0.1", port: server.port,
                                                   credential: try pinnedCredential(), timeout: 3)

        XCTAssertFalse(unpaired)
        assertNothingReached(server, "unpair")
    }

    func testAPairingClientFromThePublicInitialiserNeverTalksToAPlaintextServer() async throws {
        let server = try await plaintextServer()
        let client = PairingClient(host: "127.0.0.1", port: server.port, pin: try pin(),
                                   probe: FakeLocalNetworkProbe(), responseTimeout: 3)
        pairingClients.append(client)
        XCTAssertEqual(client.pin, try pin())

        do {
            _ = try await client.check(code: "123456")
            XCTFail("a pinned pairing check must not succeed against a plaintext server")
        } catch {}

        assertNothingReached(server, "pairing")
    }

    // MARK: - On the wire: a TLS ClientHello, never plaintext

    func testEveryPinnedTransportOpensWithATLSHandshakeAndNoTokenInClear() async throws {
        let recorder = try await RawTCPRecorder.start()
        recorders.append(recorder)
        let credential = try pinnedCredential(previous: pinnedPrevious)

        _ = try? await withDeadline(8) {
            try await WebSocketPushDetailTransport(host: "127.0.0.1", port: recorder.port, credential: credential)
                .request(itemRef: "item-1")
        }
        _ = await DeviceUnpairer.unpair(host: "127.0.0.1", port: recorder.port, credential: credential, timeout: 3)
        let pairing = PairingClient(host: "127.0.0.1", port: recorder.port, pin: try pin(),
                                    probe: FakeLocalNetworkProbe(), responseTimeout: 3)
        pairingClients.append(pairing)
        _ = try? await pairing.check(code: "123456")

        await assertEventually("three connections", timeout: 5) { recorder.acceptedCount >= 3 }
        for (index, bytes) in recorder.received.enumerated() where !bytes.isEmpty {
            XCTAssertEqual(bytes.first, 0x16, "connection \(index) starts with a TLS handshake record")
            let text = String(decoding: bytes, as: UTF8.self)
            for secret in [pinnedToken, pinnedPrevious, "Authorization", "Bearer", "GET ", "123456"] {
                XCTAssertFalse(text.contains(secret), "connection \(index): \"\(secret)\" went out in clear")
            }
        }
    }

    // MARK: - The pairing socket carries the pin and no token

    func testThePairingSocketIsOpenedWithItsPinAndNoBearer() async throws {
        let factory = ScriptedChannelFactory { _, channel in
            channel.onSend = { ch, text in
                if wireType(text) == "pair_check" {
                    ch.push(#"{"type":"pair_offer","name_hint":null,"server_id":"srv-1","challenge":"c"}"#)
                }
            }
        }
        let client = PairingClient(host: "192.168.1.20", port: 47101, transportPin: try pin(),
                                   probe: FakeLocalNetworkProbe(), responseTimeout: 3, makeChannel: factory.make)
        pairingClients.append(client)

        _ = try await client.check(code: "123456")

        XCTAssertEqual(factory.opens, [.init(host: "192.168.1.20", port: 47101, bearer: nil, pin: try pin())])
    }

    func testAPairingSocketWhoseKeyChangedIsServerKeyChangedNotUnreachable() async throws {
        let factory = ScriptedChannelFactory { _, channel in
            channel.sendError = URLError(.cancelled)
            channel.failureToReport = .serverKeyChanged(seen: "FC53 BDFA DBC7 6737")
        }
        let client = PairingClient(host: "192.168.1.20", port: 47101, transportPin: try pin(),
                                   probe: FakeLocalNetworkProbe(denied: true), responseTimeout: 3,
                                   makeChannel: factory.make)
        pairingClients.append(client)

        do {
            _ = try await client.check(code: "123456")
            XCTFail("expected serverKeyChanged")
        } catch {
            XCTAssertEqual(error as? PairingError, .serverKeyChanged(seen: "FC53 BDFA DBC7 6737"))
        }
        XCTAssertTrue(factory.allSent.isEmpty)
    }

    // MARK: - The extension's token

    func testThePushDetailTransportPresentsTheCurrentTokenNeverThePreviousOne() async throws {
        let capture = try await RawUpgradeCapture.start()
        captures.append(capture)
        // Pinless, so the plaintext capture can read the header (a pinless credential with a previous
        // token is not a real state; it isolates which token is chosen).
        let credential = DeviceCredential(token: pinnedToken, deviceId: "dev-1", serverId: "srv-1", name: "Phone",
                                          serverPin: nil, tokenSecured: false, previousToken: pinnedPrevious)
        let transport = WebSocketPushDetailTransport(host: "127.0.0.1", port: capture.port, credential: credential)

        _ = try? await withDeadline(8) { try await transport.request(itemRef: "item-1") }

        await assertEventually("the upgrade request", timeout: 5) { capture.request != nil }
        XCTAssertEqual(capture.header("Authorization"), "Bearer \(pinnedToken)")
        XCTAssertFalse(capture.request?.contains(pinnedPrevious) ?? true)
    }

    // MARK: - The enricher passes the Keychain's credential through

    func testTheEnricherHandsTheTransportTheKeychainsCredentialUnchanged() async throws {
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let state = SharedPushState(defaults: defaults)
        state.address = SharedPushState.Address(host: "100.64.0.1", port: 7777)
        state.hostClasses = ["sendai": .personal]
        let clock = ManualClock()
        defer { clock.drain() }
        let transport = FakeDetailTransport(.reply(detailFrame(itemRef: "item-1", text: "Hi"), after: 0), clock: clock)
        let handed = Box<DeviceCredential>()
        let keychain = try pinnedCredential(previous: pinnedPrevious)

        let enricher = NotificationEnricher(state: state, credential: { keychain },
                                            transport: { _, credential in handed.set(credential); return transport },
                                            clock: clock)
        let info: [AnyHashable: Any] = [
            "aps": ["alert": ["title": "Mother · sendai", "body": "Job asked"], "mutable-content": 1],
            "item": "item-1", "kind": "mother", "host": "sendai", "ref": "Job",
        ]
        _ = await enricher.enrich(userInfo: info, contract: NotificationContent(title: "Mother · sendai", body: "Job asked"))

        XCTAssertEqual(handed.value, keychain, "the credential, its pin and its current token, as the Keychain holds them")
        XCTAssertEqual(handed.value?.serverPin, try pin())
    }
}
