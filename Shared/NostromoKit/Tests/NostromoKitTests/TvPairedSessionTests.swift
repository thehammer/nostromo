// NostromoKit — TvPairedSessionTests.swift
//
// What runs after an Apple TV is paired (docs/device-tv.md T8):
//   - a launch resumes a credential only when the address it was paired at is still there (a credential
//     alone is an orphan and is deleted);
//   - `401 revoked` / `401 unknown` on any later request forget the pairing and say so; other errors do not;
//   - "Unpair this Apple TV" posts /v1/tv/unpair with the bearer, pinned, and forgets on success; an
//     unreachable server leaves the TV paired and says so; a `401` means the server already forgot it.

import XCTest
@testable import NostromoKit

@MainActor
final class TvPairedSessionTests: XCTestCase {

    private func credential() throws -> DeviceCredential {
        DeviceCredential(token: "tv-token-secret", deviceId: "dev_abcdefghijkl", serverId: "srv", name: "Example Mac",
                         serverPin: try TLSFixtures.vectorPin(), tokenSecured: true)
    }

    private let address = TvServerAddress(host: "kobe.local", port: 8443, addresses: ["192.0.2.10"], primaryName: "Example Mac")

    private struct Rig {
        let transport: FakeTvTransport
        let credentials: RecordingCredentialStore
        let addresses: InMemoryTvServerAddressStore
        let session: TvPairedSession
    }

    @MainActor
    private func makeRig(paired: Bool = true, address: TvServerAddress?, _ script: [FakeTvTransport.Step] = []) throws -> Rig {
        let transport = FakeTvTransport(script)
        let stored: DeviceCredential? = paired ? try credential() : nil
        let credentials = RecordingCredentialStore(stored)
        let addresses = InMemoryTvServerAddressStore(address)
        let session = TvPairedSession(client: TvHttpClient(transport: transport), credentials: credentials, addresses: addresses)
        return Rig(transport: transport, credentials: credentials, addresses: addresses, session: session)
    }

    // MARK: - Launch

    func testAStoredCredentialAndAddressResumeAsPaired() throws {
        let rig = try makeRig(address: address)
        XCTAssertEqual(rig.session.state, .paired(primaryName: "Example Mac"))
        XCTAssertNotNil(rig.credentials.load())
        XCTAssertNotNil(rig.addresses.load())
    }

    func testACredentialWithNoAddressIsAnOrphanAndIsDeleted() throws {
        let rig = try makeRig(address: nil)
        XCTAssertEqual(rig.session.state, .unpaired)
        XCTAssertNil(rig.credentials.load(), "a token with no server to send it to is deleted, not kept")
    }

    func testNothingStoredIsUnpaired() throws {
        let rig = try makeRig(paired: false, address: nil)
        XCTAssertEqual(rig.session.state, .unpaired)
    }

    // MARK: - Revoked or unknown

    func testARevokedOrUnknownTokenClearsTheCredentialAndTheAddressAndSaysNoLongerPaired() throws {
        for error in [TvApiError.revoked, TvApiError.unknown] {
            let rig = try makeRig(address: address)
            rig.session.report(error)
            XCTAssertEqual(rig.session.state, .noLongerPaired, "\(error)")
            XCTAssertNil(rig.credentials.load(), "\(error)")
            XCTAssertNil(rig.addresses.load(), "\(error)")
        }
    }

    func testOtherErrorsDoNotUnpairTheTV() throws {
        let others: [TvApiError] = [.unreachable, .keyChanged, .notP256, .notFound, .expired, .origin, .notATv,
                                    .invalid, .malformed, .methodNotAllowed, .tlsRequired,
                                    .rateLimited(retryAfter: 5), .unexpected(status: 500)]
        for error in others {
            let rig = try makeRig(address: address)
            rig.session.report(error)
            XCTAssertEqual(rig.session.state, .paired(primaryName: "Example Mac"), "\(error)")
            XCTAssertNotNil(rig.credentials.load(), "\(error)")
            XCTAssertNotNil(rig.addresses.load(), "\(error)")
        }
    }

    // MARK: - Unpair

    func testUnpairPostsToTheUnpairRouteWithTheBearerPinnedToTheStoredKey() async throws {
        let rig = try makeRig(address: address, [.ok(TvFixtures.empty)])
        let stored = try credential()

        await rig.session.unpair()

        let request = try XCTUnwrap(rig.transport.requests.first)
        XCTAssertEqual(rig.transport.requests.count, 1)
        XCTAssertEqual(request.path, "/v1/tv/unpair")
        XCTAssertEqual(request.bearer, stored.token, "unpair is the one call here that carries the token")
        XCTAssertEqual(request.pin, .pinned(try XCTUnwrap(stored.serverPin)))
        XCTAssertEqual(request.server, TvServer(host: address.host, port: address.port))
        XCTAssertEqual(try tvBodyObject(request.body).count, 0, "the body is {}")
    }

    func testUnpairingForgetsThePairing() async throws {
        let rig = try makeRig(address: address, [.ok(TvFixtures.empty)])

        await rig.session.unpair()

        XCTAssertEqual(rig.session.state, .unpaired)
        XCTAssertNil(rig.credentials.load())
        XCTAssertNil(rig.addresses.load())
        XCTAssertFalse(rig.session.unpairFailed)
    }

    func testUnpairingWhenTheServerCannotBeReachedKeepsTheTVPairedAndSaysSo() async throws {
        let rig = try makeRig(address: address, [.fail(.unreachable)])

        await rig.session.unpair()

        XCTAssertEqual(rig.session.state, .paired(primaryName: "Example Mac"))
        XCTAssertTrue(rig.session.unpairFailed)
        XCTAssertNotNil(rig.credentials.load(), "the server still has this TV: keep the token to try again")
        XCTAssertNotNil(rig.addresses.load())
    }

    func testUnpairingWhenTheServerFailsKeepsTheTVPaired() async throws {
        let rig = try makeRig(address: address, [.status(500)])

        await rig.session.unpair()

        XCTAssertEqual(rig.session.state, .paired(primaryName: "Example Mac"))
        XCTAssertTrue(rig.session.unpairFailed)
        XCTAssertNotNil(rig.credentials.load())
    }

    func testUnpairingWhenTheServerAlreadyForgotTheTVClearsIt() async throws {
        for code in ["revoked", "unknown"] {
            let rig = try makeRig(address: address, [.status(401, code)])

            await rig.session.unpair()

            XCTAssertEqual(rig.session.state, .unpaired, code)
            XCTAssertNil(rig.credentials.load(), code)
            XCTAssertNil(rig.addresses.load(), code)
            XCTAssertFalse(rig.session.unpairFailed, code)
        }
    }

    func testARetriedUnpairThatSucceedsClearsTheFailureNotice() async throws {
        let rig = try makeRig(address: address, [.fail(.unreachable), .ok(TvFixtures.empty)])

        await rig.session.unpair()
        XCTAssertTrue(rig.session.unpairFailed)
        await rig.session.unpair()

        XCTAssertEqual(rig.session.state, .unpaired)
        XCTAssertFalse(rig.session.unpairFailed)
        XCTAssertNil(rig.credentials.load())
    }
}
