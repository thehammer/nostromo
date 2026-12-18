import XCTest
import Foundation

// The environment-access wire (`EnvAccessWire.swift`) against the golden files the daemon's tests pin
// (`tests/fixtures/env_access/`), and the client's routing of those frames (`NostromodClient.decode`).
//
//   * Every fixture in the directory is checked: a new fixture with no check here fails the suite.
//   * Server fixtures decode into their type; client fixtures equal what the matching message encodes.
//   * G3-5: nothing on this wire can carry a command, query, path, host, account id or SSO URL.
//     Every wire key is on an explicit allowlist of closed facts, so a field that could hold one cannot
//     be added without someone changing this test on purpose.

final class EnvAccessWireTests: XCTestCase {

    private let requestId = "6b0f3c1e-8a52-4d7e-9c41-2f5e7a9d0b13"
    private let previewId = "0c9d2f64-51b7-4e0a-b3a8-7d1e6f4a2c95"

    // MARK: Fixtures

    /// `<repo>`: the test files are three directories below the root.
    private static func repoRoot(file: StaticString = #filePath) -> URL {
        var url = URL(fileURLWithPath: "\(file)")
        for _ in 0..<3 { url.deleteLastPathComponent() }
        return url
    }

    private static func fixtureDirectory(file: StaticString = #filePath) -> URL {
        repoRoot(file: file).appendingPathComponent("tests/fixtures/env_access")
    }

    private func fixtureData(_ name: String) throws -> Data {
        try Data(contentsOf: Self.fixtureDirectory().appendingPathComponent(name))
    }

    private func fixtureObject(_ name: String) throws -> [String: Any] {
        try XCTUnwrap(try JSONSerialization.jsonObject(with: try fixtureData(name)) as? [String: Any])
    }

    private func decode<T: Decodable>(_ type: T.Type, fixture name: String) throws -> T {
        try JSONDecoder().decode(T.self, from: try fixtureData(name))
    }

    private func data(_ object: [String: Any]) throws -> Data {
        try JSONSerialization.data(withJSONObject: object)
    }

    private func confirmFrame(fixture name: String) throws -> EnvTunnelConfirmFrame {
        try XCTUnwrap(EnvTunnelConfirmFrame.decode(raw: try fixtureData(name)), "\(name) names its request")
    }

    private func confirmRequest(fixture name: String) throws -> EnvTunnelConfirmRequest {
        guard case .request(let request) = try confirmFrame(fixture: name) else {
            XCTFail("\(name) should decode as a request")
            throw XCTSkip("not a request")
        }
        return request
    }

    // MARK: Every fixture has a check

    private var serverChecks: [String: () throws -> Void] {
        [
            "server-env-tunnel-confirm-request.json": { try self.checkConfirmRequest() },
            "server-env-tunnel-confirm-request-no-focus.json": { try self.checkConfirmRequestWithoutFocus() },
            "server-env-tunnel-resolved.json": { try self.checkResolved() },
            "server-env-tunnel-opened.json": { try self.checkOpened() },
            "server-env-tunnel-refused.json": { try self.checkRefused() },
            "server-env-tunnel-list.json": { try self.checkList() },
            "server-env-policy-preview.json": { try self.checkPreview() },
            "server-env-policy-preview-first-load.json": { try self.checkFirstLoadPreview() },
            "server-env-policy-state.json": { try self.checkRejectedStateWithRefusal() },
            "server-env-policy-state-loaded.json": { try self.checkLoadedState() },
        ]
    }

    /// The watcher's frame (G2w). Its fixtures come with G2w's change, which may land before or after this
    /// one, so they are checked when present and never required: `testTheWatcherNoticeDecodes...` below
    /// pins the same frames inline.
    private let watcherFixtures: [String: (action: String, kind: String, focusTag: String?)] = [
        "server-env-tunnel-unsanctioned.json": ("killed", "ssm_start_session", "cody-fixture"),
        "server-env-tunnel-unsanctioned-none.json": ("seen", "session_manager_plugin", nil),
    ]

    private var clientChecks: [String: EnvAccessClientMessage] {
        [
            "client-env-tunnel-confirm-answer.json": .confirmAnswer(requestId: requestId, approve: true),
            "client-env-policy-reload-preview.json": .policyReloadPreview,
            "client-env-policy-reload-confirm.json": .policyReloadConfirm(previewId: previewId),
            "client-env-tunnel-open.json": .tunnelOpen(tunnelId: "staging-portal-read"),
            "client-env-tunnel-close.json": .tunnelClose(tunnelId: "staging-portal-read"),
            "client-env-tunnel-list.json": .tunnelList,
        ]
    }

    func testEveryFixtureInTheDirectoryIsCheckedAndEveryCheckHasAFixture() throws {
        let names = try FileManager.default.contentsOfDirectory(atPath: Self.fixtureDirectory().path)
            .filter { $0.hasSuffix(".json") }
        XCTAssertGreaterThan(names.count, 10, "the fixture directory should be found")
        let checked = Set(serverChecks.keys).union(clientChecks.keys).union(watcherFixtures.keys)
        XCTAssertEqual(Set(names).subtracting(checked), [], "a fixture with no check here: add one")
        XCTAssertEqual(checked.subtracting(names).subtracting(watcherFixtures.keys), [],
                       "a check for a fixture that is gone")
    }

    func testTheWatcherFixturesDecodeWhenPresent() throws {
        let present = Set(try FileManager.default.contentsOfDirectory(atPath: Self.fixtureDirectory().path))
        for (name, want) in watcherFixtures where present.contains(name) {
            let n = try decode(EnvTunnelUnsanctioned.self, fixture: name)
            XCTAssertEqual(n.action, want.action, name)
            XCTAssertEqual(n.kind, want.kind, name)
            XCTAssertEqual(n.focusTag, want.focusTag, name)
        }
    }

    func testTheWatcherNoticeDecodesAndIsRoutedByTheClient() throws {
        let killed: [String: Any] = ["type": "env_tunnel_unsanctioned", "kind": "ssm_start_session",
                                     "focus_tag": "cody-fixture", "action": "killed"]
        guard case .envTunnelUnsanctioned(let k) = try decodedMessage(object: killed) else {
            return XCTFail("a watcher notice is routed")
        }
        XCTAssertEqual(k.notice, EnvTunnelNotice(kind: .killed, focusTag: "cody-fixture"))

        let seen: [String: Any] = ["type": "env_tunnel_unsanctioned", "kind": "session_manager_plugin",
                                   "focus_tag": NSNull(), "action": "seen"]
        guard case .envTunnelUnsanctioned(let s) = try decodedMessage(object: seen) else {
            return XCTFail("a watcher notice with no focus is routed")
        }
        XCTAssertEqual(s.notice, EnvTunnelNotice(kind: .seen, focusTag: nil))
    }

    func testAnActionTheAppDoesNotKnowIsWordedAsSeenNeverAsStopped() throws {
        let frame: [String: Any] = ["kind": "ecs_run_task", "focus_tag": "cody-fixture", "action": "paused"]
        let n = try JSONDecoder().decode(EnvTunnelUnsanctioned.self, from: try data(frame))
        XCTAssertEqual(n.notice.kind, .seen)
    }

    func testEveryServerFixtureDecodesIntoItsType() throws {
        for (name, check) in serverChecks {
            XCTAssertNoThrow(try check(), name)
        }
    }

    func testEveryClientFixtureIsExactlyWhatItsMessageEncodes() throws {
        for (name, message) in clientChecks {
            let fixture = try fixtureObject(name)
            XCTAssertEqual(fixture["type"] as? String, message.wireType, name)
            XCTAssertEqual(NSDictionary(dictionary: message.jsonObject), NSDictionary(dictionary: fixture), name)
            let encoded = try XCTUnwrap(message.encoded(), name)
            let roundTripped = try XCTUnwrap(try JSONSerialization.jsonObject(with: encoded) as? [String: Any], name)
            XCTAssertEqual(NSDictionary(dictionary: roundTripped), NSDictionary(dictionary: fixture), name)
        }
    }

    // MARK: Server frames, field by field

    private func checkConfirmRequest() throws {
        let r = try confirmRequest(fixture: "server-env-tunnel-confirm-request.json")
        XCTAssertEqual(r.requestId, requestId)
        XCTAssertEqual(r.tunnelId, "production-portal-read")
        XCTAssertEqual(r.envClass, "production")
        XCTAssertEqual(r.access, "read")
        XCTAssertEqual(r.hostClass, "portal database")
        XCTAssertEqual(r.launcher, "staging-db")
        XCTAssertEqual(r.ttlSecs, 900)
        XCTAssertEqual(r.focusTag, "cody-fixture")
        XCTAssertEqual(r.expiresAt, "2026-12-16T15:02:00Z")
    }

    private func checkConfirmRequestWithoutFocus() throws {
        let r = try confirmRequest(fixture: "server-env-tunnel-confirm-request-no-focus.json")
        XCTAssertEqual(r.tunnelId, "staging-portal-write")
        XCTAssertEqual(r.envClass, "staging")
        XCTAssertEqual(r.access, "write")
        XCTAssertEqual(r.ttlSecs, 1800)
        XCTAssertNil(r.focusTag, "a null focus_tag is no focus")
    }

    private func checkResolved() throws {
        let r = try decode(EnvTunnelResolved.self, fixture: "server-env-tunnel-resolved.json")
        XCTAssertEqual(r, EnvTunnelResolved(requestId: requestId, outcome: "approved"))
    }

    private func checkOpened() throws {
        let o = try decode(EnvTunnelOpened.self, fixture: "server-env-tunnel-opened.json")
        XCTAssertEqual(o, EnvTunnelOpened(tunnelId: "staging-portal-read", port: 33101, expiresAt: "2026-12-16T16:00:00Z"))
    }

    private func checkRefused() throws {
        let r = try decode(EnvTunnelRefused.self, fixture: "server-env-tunnel-refused.json")
        XCTAssertEqual(r.code, "launcher_not_sanctioned")
    }

    private func checkList() throws {
        let l = try decode(EnvTunnelList.self, fixture: "server-env-tunnel-list.json")
        XCTAssertEqual(l.tunnels, [EnvTunnelListEntry(tunnelId: "staging-portal-read", envClass: "staging", access: "read",
                                                      hostClass: "portal database", port: 33101,
                                                      expiresAt: "2026-12-16T16:00:00Z")])
    }

    private func checkPreview() throws {
        let p = try decode(EnvPolicyPreview.self, fixture: "server-env-policy-preview.json")
        XCTAssertEqual(p.previewId, previewId)
        XCTAssertEqual(p.state, "loaded")
        XCTAssertNil(p.reason)
        XCTAssertEqual(p.tunnels, [
            EnvPolicyPreviewTunnel(id: "staging-portal-read", envClass: "staging", access: "read",
                                   hostClass: "portal database", ttlSecs: 3600,
                                   readOnlyDbUser: true, change: "unchanged", changed: []),
            EnvPolicyPreviewTunnel(id: "staging-portal-write", envClass: "staging", access: "write",
                                   hostClass: "portal database", ttlSecs: 1800,
                                   readOnlyDbUser: false, change: "changed",
                                   changed: ["read_only_db_user", "target"]),
            EnvPolicyPreviewTunnel(id: "production-portal-read", envClass: "production", access: "read",
                                   hostClass: "portal database", ttlSecs: 900,
                                   readOnlyDbUser: true, change: "added", changed: []),
        ])
        XCTAssertEqual(p.launchers, [
            EnvPolicyPreviewLauncher(name: "staging-db", tunnels: ["staging-portal-read", "production-portal-read"],
                                     hashChanged: true, change: "changed", changed: ["tunnels"]),
        ])
        XCTAssertEqual(p.current, "loaded")
        XCTAssertTrue(p.showsChanges)
        XCTAssertEqual(p.removedTunnels, [
            EnvPolicyPreviewTunnel(id: "staging-reports-read", envClass: "staging", access: "read",
                                   hostClass: "reports database", ttlSecs: 7200,
                                   readOnlyDbUser: true, change: "removed", changed: []),
        ])
        XCTAssertEqual(p.removedLaunchers, [])
        XCTAssertEqual(p.watcher, "observe")
        XCTAssertEqual(p.settingsChanged, ["watcher"])
    }

    private func checkFirstLoadPreview() throws {
        let p = try decode(EnvPolicyPreview.self, fixture: "server-env-policy-preview-first-load.json")
        XCTAssertEqual(p.previewId, previewId)
        XCTAssertEqual(p.state, "loaded")
        XCTAssertEqual(p.current, "absent")
        XCTAssertTrue(p.showsChanges, "a daemon that names its current state sends change marks")
        XCTAssertEqual(p.tunnels, [
            EnvPolicyPreviewTunnel(id: "staging-portal-read", envClass: "staging", access: "read",
                                   hostClass: "portal database", ttlSecs: 3600,
                                   readOnlyDbUser: true, change: "added", changed: []),
            EnvPolicyPreviewTunnel(id: "production-portal-read", envClass: "production", access: "read",
                                   hostClass: "portal database", ttlSecs: 900,
                                   readOnlyDbUser: true, change: "added", changed: []),
        ])
        XCTAssertEqual(p.launchers, [
            EnvPolicyPreviewLauncher(name: "staging-db", tunnels: ["staging-portal-read"], hashChanged: true,
                                     change: "added", changed: []),
        ])
        XCTAssertEqual(p.removedTunnels, [])
        XCTAssertEqual(p.removedLaunchers, [])
        XCTAssertEqual(p.watcher, "enforce")
        XCTAssertEqual(p.settingsChanged, [])
    }

    /// The keys an older daemon never sent.
    private static let changeMarkKeys = ["current", "removed_tunnels", "removed_launchers", "watcher", "settings_changed"]

    func testAPreviewFromADaemonThatSendsNoChangeMarksDecodesWithNoMarksAndSaysSo() throws {
        var frame = try fixtureObject("server-env-policy-preview.json")
        for key in Self.changeMarkKeys { frame.removeValue(forKey: key) }
        frame["tunnels"] = (try XCTUnwrap(frame["tunnels"] as? [[String: Any]])).map { t -> [String: Any] in
            var t = t
            for key in ["read_only_db_user", "change", "changed"] { t.removeValue(forKey: key) }
            return t
        }
        frame["launchers"] = (try XCTUnwrap(frame["launchers"] as? [[String: Any]])).map { l -> [String: Any] in
            var l = l
            for key in ["change", "changed"] { l.removeValue(forKey: key) }
            return l
        }
        let p = try JSONDecoder().decode(EnvPolicyPreview.self, from: try data(frame))
        XCTAssertNil(p.current)
        XCTAssertFalse(p.showsChanges)
        XCTAssertEqual(p.removedTunnels, [])
        XCTAssertEqual(p.removedLaunchers, [])
        XCTAssertNil(p.watcher)
        XCTAssertEqual(p.settingsChanged, [])
        XCTAssertEqual(p.tunnels.count, 3)
        for t in p.tunnels {
            XCTAssertNil(t.readOnlyDbUser, t.id)
            XCTAssertNil(t.change, t.id)
            XCTAssertEqual(t.changed, [], t.id)
        }
        XCTAssertNil(p.launchers[0].change)
        XCTAssertEqual(p.launchers[0].changed, [])
        XCTAssertTrue(p.launchers[0].hashChanged, "hash_changed keeps its meaning")
    }

    func testTheDaemonsNewChangeKeysAreAllOptionalWhenDecoding() throws {
        // Dropping any one new key (alone) from a golden frame must not cost the frame.
        for key in Self.changeMarkKeys {
            var frame = try fixtureObject("server-env-policy-preview.json")
            frame.removeValue(forKey: key)
            XCTAssertNoThrow(try JSONDecoder().decode(EnvPolicyPreview.self, from: try data(frame)), key)
        }
        for key in ["read_only_db_user", "change", "changed"] {
            var frame = try fixtureObject("server-env-policy-preview.json")
            var tunnels = try XCTUnwrap(frame["tunnels"] as? [[String: Any]])
            tunnels[1].removeValue(forKey: key)
            frame["tunnels"] = tunnels
            XCTAssertNoThrow(try JSONDecoder().decode(EnvPolicyPreview.self, from: try data(frame)), key)
        }
    }

    private func checkRejectedStateWithRefusal() throws {
        let s = try decode(EnvPolicyState.self, fixture: "server-env-policy-state.json")
        XCTAssertEqual(s, EnvPolicyState(state: "rejected", reason: "parse_error", refused: "preview_stale"))
    }

    private func checkLoadedState() throws {
        let s = try decode(EnvPolicyState.self, fixture: "server-env-policy-state-loaded.json")
        XCTAssertEqual(s, EnvPolicyState(state: "loaded", reason: nil, refused: nil))
    }

    // MARK: Tolerance

    func testUnknownExtraFieldsAreIgnored() throws {
        var request = try fixtureObject("server-env-tunnel-confirm-request.json")
        request["future_field"] = "something new"
        guard case .request(let r)? = EnvTunnelConfirmFrame.decode(raw: try data(request)) else {
            return XCTFail("an extra field must not cost the frame")
        }
        XCTAssertEqual(r, try confirmRequest(fixture: "server-env-tunnel-confirm-request.json"))

        var preview = try fixtureObject("server-env-policy-preview.json")
        preview["future_field"] = ["nested": 1]
        let p = try JSONDecoder().decode(EnvPolicyPreview.self, from: try data(preview))
        XCTAssertEqual(p, try decode(EnvPolicyPreview.self, fixture: "server-env-policy-preview.json"))

        var state = try fixtureObject("server-env-policy-state.json")
        state["future_field"] = true
        XCTAssertEqual(try JSONDecoder().decode(EnvPolicyState.self, from: try data(state)),
                       try decode(EnvPolicyState.self, fixture: "server-env-policy-state.json"))
    }

    // MARK: The confirm frame, whole or malformed

    func testAConfirmFrameMissingAFieldButNamingItsRequestIsMalformedSoItCanBeDenied() throws {
        for dropped in ["launcher", "ttl_secs", "focus_tag", "class", "access", "host_class", "tunnel_id", "expires_at"] {
            var frame = try fixtureObject("server-env-tunnel-confirm-request.json")
            frame.removeValue(forKey: dropped)
            XCTAssertEqual(EnvTunnelConfirmFrame.decode(raw: try data(frame)), .malformed(requestId: requestId),
                           "without \(dropped)")
        }
    }

    func testAConfirmFrameWithAWronglyTypedFieldButARequestIdIsMalformed() throws {
        var frame = try fixtureObject("server-env-tunnel-confirm-request.json")
        frame["ttl_secs"] = "900"
        XCTAssertEqual(EnvTunnelConfirmFrame.decode(raw: try data(frame)), .malformed(requestId: requestId))
    }

    func testAConfirmFrameWithNoRequestIdHasNothingToAnswer() throws {
        var frame = try fixtureObject("server-env-tunnel-confirm-request.json")
        frame.removeValue(forKey: "request_id")
        XCTAssertNil(EnvTunnelConfirmFrame.decode(raw: try data(frame)))
        XCTAssertNil(EnvTunnelConfirmFrame.decode(raw: Data("not json".utf8)))
    }

    func testAnUnknownClassStillDecodesAsARequestSoTheSheetCanRefuseIt() throws {
        var frame = try fixtureObject("server-env-tunnel-confirm-request.json")
        frame["class"] = "qa"
        guard case .request(let r)? = EnvTunnelConfirmFrame.decode(raw: try data(frame)) else {
            return XCTFail("an unknown class must reach the confirm path as a value")
        }
        XCTAssertEqual(r.envClass, "qa")
    }

    // MARK: G3-5: no command, query, path, host, account or SSO URL can reach a view

    /// Every wire key this app decodes or encodes. Adding a key means adding it here on purpose.
    private let closedFactKeys: Set<String> = [
        "request_id", "tunnel_id", "class", "access", "host_class", "launcher", "ttl_secs", "focus_tag",
        "expires_at", "outcome", "port", "code", "tunnels", "id", "name", "hash_changed", "preview_id",
        "state", "reason", "refused", "launchers", "kind", "action",
        // the change marks of a policy preview
        "read_only_db_user", "change", "changed", "current", "removed_tunnels", "removed_launchers",
        "watcher", "settings_changed",
        // client frames
        "type", "approve",
    ]

    private let forbiddenFragments = ["command", "query", "path", "url", "account", "arn", "sso", "profile",
                                      "token", "secret"]

    private var wireKeySets: [(String, [String])] {
        [
            ("EnvTunnelConfirmRequest", EnvTunnelConfirmRequest.CodingKeys.allCases.map(\.rawValue)),
            ("EnvTunnelResolved", EnvTunnelResolved.CodingKeys.allCases.map(\.rawValue)),
            ("EnvTunnelOpened", EnvTunnelOpened.CodingKeys.allCases.map(\.rawValue)),
            ("EnvTunnelRefused", EnvTunnelRefused.CodingKeys.allCases.map(\.rawValue)),
            ("EnvTunnelListEntry", EnvTunnelListEntry.CodingKeys.allCases.map(\.rawValue)),
            ("EnvTunnelList", EnvTunnelList.CodingKeys.allCases.map(\.rawValue)),
            ("EnvPolicyPreviewTunnel", EnvPolicyPreviewTunnel.CodingKeys.allCases.map(\.rawValue)),
            ("EnvPolicyPreviewLauncher", EnvPolicyPreviewLauncher.CodingKeys.allCases.map(\.rawValue)),
            ("EnvPolicyPreview", EnvPolicyPreview.CodingKeys.allCases.map(\.rawValue)),
            ("EnvPolicyState", EnvPolicyState.CodingKeys.allCases.map(\.rawValue)),
            ("EnvTunnelUnsanctioned", EnvTunnelUnsanctioned.CodingKeys.allCases.map(\.rawValue)),
        ]
    }

    private func assertClosedFact(_ key: String, in owner: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(closedFactKeys.contains(key), "\(owner) has key `\(key)` outside the closed-fact allowlist",
                      file: file, line: line)
        let lower = key.lowercased()
        for fragment in forbiddenFragments {
            XCTAssertFalse(lower.contains(fragment), "\(owner).`\(key)` contains `\(fragment)`", file: file, line: line)
        }
        if lower.contains("host") {
            XCTAssertEqual(key, "host_class", "\(owner).`\(key)`: only the host_class label may mention host",
                           file: file, line: line)
        }
    }

    func testEveryWireKeyIsAClosedFactAndNoneCanHoldACommandQueryPathAccountOrUrl() {
        for (owner, keys) in wireKeySets {
            XCTAssertFalse(keys.isEmpty, owner)
            for key in keys { assertClosedFact(key, in: owner) }
        }
    }

    func testEveryKeyAClientFrameCarriesIsAClosedFact() {
        let messages: [EnvAccessClientMessage] = [
            .confirmAnswer(requestId: "r", approve: false), .policyReloadPreview, .policyReloadConfirm(previewId: "p"),
            .tunnelOpen(tunnelId: "t"), .tunnelClose(tunnelId: "t"), .tunnelList,
        ]
        for message in messages {
            for key in message.jsonObject.keys { assertClosedFact(key, in: message.wireType) }
        }
    }

    /// The stored properties of the decoded types, recursively (not the wire keys): what a view could read.
    private func propertyNames(of value: Any) -> [String] {
        var names: [String] = []
        for child in Mirror(reflecting: value).children {
            if let label = child.label, label != "some" { names.append(label) }
            names.append(contentsOf: propertyNames(of: child.value))
        }
        return names
    }

    func testNoDecodedTypeHasAPropertyThatCouldHoldACommandQueryPathAccountOrUrl() throws {
        let decoded: [(String, Any)] = [
            ("confirm request", try confirmRequest(fixture: "server-env-tunnel-confirm-request.json")),
            ("resolved", try decode(EnvTunnelResolved.self, fixture: "server-env-tunnel-resolved.json")),
            ("opened", try decode(EnvTunnelOpened.self, fixture: "server-env-tunnel-opened.json")),
            ("refused", try decode(EnvTunnelRefused.self, fixture: "server-env-tunnel-refused.json")),
            ("list", try decode(EnvTunnelList.self, fixture: "server-env-tunnel-list.json")),
            ("preview", try decode(EnvPolicyPreview.self, fixture: "server-env-policy-preview.json")),
            ("first-load preview", try decode(EnvPolicyPreview.self, fixture: "server-env-policy-preview-first-load.json")),
            ("state", try decode(EnvPolicyState.self, fixture: "server-env-policy-state.json")),
        ]
        for (owner, value) in decoded {
            let names = propertyNames(of: value)
            XCTAssertFalse(names.isEmpty, owner)
            for name in names {
                let lower = name.lowercased()
                for fragment in forbiddenFragments {
                    XCTAssertFalse(lower.contains(fragment), "\(owner) has a property `\(name)` containing `\(fragment)`")
                }
                if lower.contains("host") {
                    XCTAssertEqual(name, "hostClass", "\(owner) has a property `\(name)` that mentions host")
                }
            }
        }
    }

    // MARK: Client frames

    func testAConfirmAnswerEncodesApproveAsAJSONBooleanForBothValues() throws {
        for approve in [true, false] {
            let message = EnvAccessClientMessage.confirmAnswer(requestId: requestId, approve: approve)
            let encoded = try XCTUnwrap(message.encoded())
            let text = try XCTUnwrap(String(data: encoded, encoding: .utf8))
            XCTAssertTrue(text.contains("\"approve\":\(approve)"), "approve must be a bare JSON boolean: \(text)")
            let object = try XCTUnwrap(try JSONSerialization.jsonObject(with: encoded) as? [String: Any])
            let number = try XCTUnwrap(object["approve"] as? NSNumber)
            XCTAssertEqual(CFGetTypeID(number), CFBooleanGetTypeID(), "approve is a boolean, not 0/1")
            XCTAssertEqual(number.boolValue, approve)
            XCTAssertEqual(object["request_id"] as? String, requestId)
            XCTAssertEqual(object["type"] as? String, "env_tunnel_confirm_answer")
            XCTAssertEqual(Set(object.keys), ["type", "request_id", "approve"])
        }
    }

    // MARK: The client's routing

    func testTheClientDeclaresTheEnvTunnelConfirmCapabilityLast() {
        XCTAssertEqual(NostromodClient.envTunnelConfirmCapability, "env_tunnel_confirm")
        XCTAssertEqual(NostromodClient.operatorCapabilities.last, "env_tunnel_confirm")
        XCTAssertEqual(NostromodClient.operatorCapabilities,
                       ["terminal_ui", "remote_shell_confirm", "terminal_follow_ui", "terminal_staging_ui",
                        "terminal_staging_only_ui", "run_command_ui", "command_offers_ui", "env_tunnel_confirm"])
    }

    private func decodedMessage(fixture name: String) throws -> ServerMsg {
        let raw = try fixtureData(name)
        let object = try fixtureObject(name)
        return NostromodClient(socketPath: "/dev/null").decode(type_: try XCTUnwrap(object["type"] as? String),
                                                               json: object, raw: raw)
    }

    private func decodedMessage(object: [String: Any]) throws -> ServerMsg {
        let raw = try data(object)
        return NostromodClient(socketPath: "/dev/null").decode(type_: try XCTUnwrap(object["type"] as? String),
                                                               json: object, raw: raw)
    }

    func testTheClientTurnsAConfirmRequestFrameIntoAServerMessage() throws {
        let message = try decodedMessage(fixture: "server-env-tunnel-confirm-request.json")
        guard case .envTunnelConfirm(.request(let r)) = message else { return XCTFail("decoded as \(message)") }
        XCTAssertEqual(r.requestId, requestId)
        XCTAssertEqual(r.envClass, "production")
        XCTAssertEqual(r.focusTag, "cody-fixture")
    }

    func testTheClientTurnsAConfirmRequestWithoutAFocusIntoAServerMessage() throws {
        let message = try decodedMessage(fixture: "server-env-tunnel-confirm-request-no-focus.json")
        guard case .envTunnelConfirm(.request(let r)) = message else { return XCTFail("decoded as \(message)") }
        XCTAssertNil(r.focusTag)
    }

    func testTheClientKeepsAMalformedConfirmRequestSoItCanBeDenied() throws {
        var frame = try fixtureObject("server-env-tunnel-confirm-request.json")
        frame.removeValue(forKey: "launcher")
        let message = try decodedMessage(object: frame)
        guard case .envTunnelConfirm(.malformed(let id)) = message else {
            return XCTFail("a frame that names its request must still reach the confirm path (decoded as \(message))")
        }
        XCTAssertEqual(id, requestId)
    }

    func testTheClientTurnsAResolvedFrameIntoAServerMessage() throws {
        let message = try decodedMessage(fixture: "server-env-tunnel-resolved.json")
        guard case .envTunnelResolved(let r) = message else { return XCTFail("decoded as \(message)") }
        XCTAssertEqual(r, EnvTunnelResolved(requestId: requestId, outcome: "approved"))
    }

    func testTheClientTurnsAPolicyPreviewFrameIntoAServerMessage() throws {
        let message = try decodedMessage(fixture: "server-env-policy-preview.json")
        guard case .envPolicyPreview(let p) = message else { return XCTFail("decoded as \(message)") }
        XCTAssertEqual(p.previewId, previewId)
        XCTAssertEqual(p.tunnels.count, 3)
        XCTAssertEqual(p.launchers.count, 1)
        XCTAssertEqual(p.current, "loaded")
        XCTAssertEqual(p.settingsChanged, ["watcher"])
    }

    func testTheClientTurnsAPolicyStateFrameIntoAServerMessage() throws {
        let message = try decodedMessage(fixture: "server-env-policy-state.json")
        guard case .envPolicyState(let s) = message else { return XCTFail("decoded as \(message)") }
        XCTAssertEqual(s, EnvPolicyState(state: "rejected", reason: "parse_error", refused: "preview_stale"))
    }

    func testAFrameWithAnUnknownTypeStillDecodesAsUnknown() throws {
        let message = try decodedMessage(object: ["type": "env_something_new", "request_id": requestId])
        guard case .unknown = message else { return XCTFail("decoded as \(message)") }
    }
}
