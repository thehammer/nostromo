// DiagPrivacyTests — no text gets into a snapshot. Marker strings go into every identity input; the encoded
// snapshot must hold none of them, and every string it does hold must be a closed enum value or a validated id.

import XCTest
@testable import NostromoKit

final class DiagPrivacyTests: XCTestCase {
    private let marker = "CLIENTDIAG-MARKER someone@example.com 4155550123"
    private let leakNeedles = ["CLIENTDIAG", "MARKER", "someone", "example.com", "4155550123", "5550123"]

    private enum Slot: CaseIterable { case version, build, commit, date, osFamily, osVersion, deviceModel }

    /// A valid identity with the marker planted in exactly one slot.
    private func identity(marker slot: Slot) -> DiagIdentity {
        func pick(_ s: Slot, _ valid: String) -> String { s == slot ? marker : valid }
        return DiagIdentity(
            appVersion: pick(.version, "1.4"), build: pick(.build, "212"),
            buildIdentity: BuildIdentity(commit: pick(.commit, "81f40b076db1"), date: pick(.date, "2026-12-10"), dirty: true),
            osFamily: pick(.osFamily, "ios"), osVersion: pick(.osVersion, "18.2"), deviceModel: pick(.deviceModel, "iPhone17,2"))
    }

    private func snapshot(marker slot: Slot) -> ClientDiagSnapshot {
        let r = DiagRecorder(clock: ManualDiagClock(), isEnabled: true)
        r.recordMainProbe(delayMs: 5)
        return r.snapshot(reason: .manual, identity: identity(marker: slot))
    }

    private func markerSnapshot() -> ClientDiagSnapshot { snapshot(marker: .version) }

    /// Each marker goes in each slot on its own: it never reaches the snapshot or the report frame, and the
    /// slot it was in reads `unknown`.
    func testMarkerInEachSlotNeverAppearsAndThatSlotIsUnknown() {
        for slot in Slot.allCases {
            let snapshot = snapshot(marker: slot)
            let frame = ClientDiagnosticsReport(seq: 1, snapshot: snapshot)
            for data in [snapshot.encodedJSON(), frame.encodedJSON()] {
                let text = String(decoding: data, as: UTF8.self)
                for needle in leakNeedles { XCTAssertFalse(text.contains(needle), "\(needle) leaked from \(slot)") }
            }
            switch slot {
            case .version: XCTAssertEqual(snapshot.app.version, "unknown")
            case .build: XCTAssertEqual(snapshot.app.build, "unknown")
            case .commit:
                XCTAssertEqual(snapshot.app.commit, "unknown")
                XCTAssertFalse(snapshot.app.dirty)
            case .date: XCTAssertEqual(snapshot.app.commit, "81f40b076db1")  // the date is never sent
            case .osFamily: XCTAssertEqual(snapshot.os.family, .unknown)
            case .osVersion: XCTAssertEqual(snapshot.os.version, "unknown")
            case .deviceModel: XCTAssertEqual(snapshot.device.model, "unknown")
            }
        }
    }

    /// The one deliberate gap: `BuildIdentity.isValidCommit` takes any 7-40 lowercase hex characters, so a
    /// 10-digit number is a valid commit. The commit comes from the build script, not from a person or the
    /// phone, so this is accepted (a real short hash can be all digits). Documented in `docs/client-diagnostics.md`.
    func testACommitThatIsAllDigitsPassesAsAKnownException() {
        let id = DiagIdentity(
            appVersion: "1.4", build: "212", buildIdentity: BuildIdentity(commit: "4155550123", date: "2026-12-10", dirty: false),
            osFamily: "ios", osVersion: "18.2", deviceModel: "iPhone17,2")
        XCTAssertEqual(id.app.commit, "4155550123")
    }

    /// Decoding re-validates: marker text in every string slot becomes `unknown` when re-encoded.
    func testDecodingMarkerTextInEveryStringSlotReEncodesAsUnknown() throws {
        var object = try goldenObject()
        object["app"] = ["version": marker, "build": marker, "commit": marker, "dirty": true] as [String: Any]
        object["os"] = ["family": marker, "version": marker] as [String: Any]
        object["device"] = ["model": marker] as [String: Any]
        let decoded = try JSONDecoder().decode(ClientDiagSnapshot.self, from: JSONSerialization.data(withJSONObject: object))
        let out = try XCTUnwrap(try JSONSerialization.jsonObject(with: decoded.encodedJSON()) as? [String: Any])
        XCTAssertEqual(out["app"] as? [String: AnyHashable], ["version": "unknown", "build": "unknown", "commit": "unknown", "dirty": false])
        XCTAssertEqual(out["os"] as? [String: String], ["family": "unknown", "version": "unknown"])
        XCTAssertEqual(out["device"] as? [String: String], ["model": "unknown"])
        let text = String(decoding: decoded.encodedJSON(), as: UTF8.self)
        for needle in leakNeedles { XCTAssertFalse(text.contains(needle), needle) }
    }

    /// Keys this version does not know are dropped on decode, at the top level and inside nested objects.
    func testDecodingDropsUnknownKeysAtEveryLevel() throws {
        var object = try goldenObject()
        object["extra_top"] = marker
        for key in ["app", "os", "device", "state", "main_thread", "composer", "series", "metrickit"] {
            var nested = try XCTUnwrap(object[key] as? [String: Any])
            nested["extra_nested"] = marker
            object[key] = nested
        }
        var rows = try XCTUnwrap(object["renders"] as? [[String: Any]])
        for i in rows.indices { rows[i]["extra_row"] = marker }
        object["renders"] = rows
        let decoded = try JSONDecoder().decode(ClientDiagSnapshot.self, from: JSONSerialization.data(withJSONObject: object))
        let text = String(decoding: decoded.encodedJSON(), as: UTF8.self)
        XCTAssertFalse(text.contains("extra_"))
        for needle in leakNeedles { XCTAssertFalse(text.contains(needle), needle) }
        XCTAssertEqual(decoded, DiagSnapshotGoldenTests.fullSnapshot())
    }

    private func goldenObject() throws -> [String: Any] {
        let data = DiagSnapshotGoldenTests.fullSnapshot().encodedJSON()
        return try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    func testValidatorsAcceptTheirPatternsOnly() {
        XCTAssertTrue(DiagIdentity.isValidVersion("1"))
        XCTAssertTrue(DiagIdentity.isValidVersion("18.2.1"))
        XCTAssertTrue(DiagIdentity.isValidVersion("1.2.3.4"))
        for bad in ["", "1.2.3.4.5", "12345", "1..2", "1.", ".1", "v1", "1.2 ", "1.2\n", "１.２"] {
            XCTAssertFalse(DiagIdentity.isValidVersion(bad), bad)
        }
        XCTAssertTrue(DiagIdentity.isValidBuild("212"))
        XCTAssertTrue(DiagIdentity.isValidBuild("123456.1234.1234"))
        for bad in ["", "1234567", "1.2.3.4", "1.12345", "b1"] { XCTAssertFalse(DiagIdentity.isValidBuild(bad), bad) }
        XCTAssertTrue(DiagIdentity.isValidModel("iPhone17,2"))
        XCTAssertTrue(DiagIdentity.isValidModel("iPad14,10"))
        XCTAssertTrue(DiagIdentity.isValidModel("simulator"))
        for bad in ["", "iPhone", "iPhone1234,1", "iPhone1,123", "iPhone1;2", "Mac14,2", "iPhone17,2 ", "iPhone,2"] {
            XCTAssertFalse(DiagIdentity.isValidModel(bad), bad)
        }
    }

    /// Every string leaf of the encoded JSON is an enum raw value from a closed set or matches its validator.
    func testEveryEncodedStringLeafIsClosedOrValidated() throws {
        for snapshot in [markerSnapshot(), DiagSnapshotGoldenTests.fullSnapshot()] {
            let object = try JSONSerialization.jsonObject(with: snapshot.encodedJSON())
            var leaves: [(path: String, value: String)] = []
            collectStrings(object, path: "", into: &leaves)
            XCTAssertFalse(leaves.isEmpty)
            for (path, value) in leaves {
                XCTAssertTrue(isAllowed(path, value), "\(path) = \(value)")
            }
        }
    }

    /// The Swift value itself: its only `String` properties are the four validated identifiers.
    func testOnlyValidatedIdentifiersAreStringsInTheValue() {
        var found: [String: String] = [:]
        collectStringProperties(Mirror(reflecting: DiagSnapshotGoldenTests.fullSnapshot()), into: &found)
        XCTAssertEqual(Set(found.keys), ["version", "build", "commit", "model"])
    }

    func testRecorderPublicAPIHasNoStringParameter() throws {
        let kit = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let source = try String(contentsOf: kit.appendingPathComponent("Sources/NostromoKit/Diagnostics/DiagRecorder.swift"), encoding: .utf8)
        let publicLines = source.split(separator: "\n").filter { $0.contains("public ") }
        XCTAssertGreaterThan(publicLines.count, 8)
        for line in publicLines {
            for banned in ["String", "Substring", "Any", "Data", "Character"] {
                XCTAssertFalse(line.contains(banned), "public API takes \(banned): \(line)")
            }
        }
    }

    func testDiagnosticsImportNothingPlatformSpecific() throws {
        let kit = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let dir = kit.appendingPathComponent("Sources/NostromoKit/Diagnostics")
        let files = try FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)
        XCTAssertGreaterThanOrEqual(files.count, 7)
        for file in files where file.pathExtension == "swift" {
            let imports = try String(contentsOf: file, encoding: .utf8).split(separator: "\n").filter { $0.hasPrefix("import ") }
            XCTAssertEqual(imports.map(String.init), ["import Foundation"], file.lastPathComponent)
        }
    }

    // MARK: - Helpers

    private func collectStrings(_ node: Any, path: String, into out: inout [(path: String, value: String)]) {
        if let s = node as? String {
            out.append((path, s))
        } else if let dict = node as? [String: Any] {
            for (k, v) in dict { collectStrings(v, path: path.isEmpty ? k : "\(path).\(k)", into: &out) }
        } else if let array = node as? [Any] {
            for v in array { collectStrings(v, path: path + "[]", into: &out) }
        }
    }

    private func collectStringProperties(_ mirror: Mirror, into found: inout [String: String]) {
        for child in mirror.children {
            if let s = child.value as? String, let label = child.label {
                found[label] = s
            } else if let nested = child.value as? [Any] {
                for item in nested { collectStringProperties(Mirror(reflecting: item), into: &found) }
            } else {
                collectStringProperties(Mirror(reflecting: child.value), into: &found)
            }
        }
    }

    private func isAllowed(_ path: String, _ value: String) -> Bool {
        let unknown = DiagIdentity.unknownValue
        switch path {
        case "reason": return DiagReason(rawValue: value) != nil
        case "os.family": return DiagOSFamily(rawValue: value) != nil
        case "state.thermal": return DiagThermal(rawValue: value) != nil
        case "renders[].view": return DiagView(rawValue: value) != nil
        case "app.version", "os.version": return value == unknown || DiagIdentity.isValidVersion(value)
        case "app.build": return value == unknown || DiagIdentity.isValidBuild(value)
        case "app.commit": return BuildIdentity.isValidCommit(value)
        case "device.model": return value == unknown || DiagIdentity.isValidModel(value)
        default: return false
        }
    }
}
