// DiagPrivacyTests — no text gets into a snapshot. Marker strings go into every identity input; the encoded
// snapshot must hold none of them, and every string it does hold must be a closed enum value or a validated id.

import XCTest
@testable import NostromoKit

final class DiagPrivacyTests: XCTestCase {
    private let markers = [
        "CLIENTDIAG-MARKER-HOST studio", "Run the tests please MARKER", "someone@example.com", "4155550123",
    ]

    private func markerIdentity() -> DiagIdentity {
        DiagIdentity(
            appVersion: markers[0], build: markers[1],
            buildIdentity: BuildIdentity(commit: markers[2], date: markers[3], dirty: true),
            osFamily: markers[2], osVersion: markers[3], deviceModel: markers[0])
    }

    private func markerSnapshot() -> ClientDiagSnapshot {
        let r = DiagRecorder(clock: ManualDiagClock(), isEnabled: true)
        r.recordMainProbe(delayMs: 5)
        return r.snapshot(reason: .manual, identity: markerIdentity())
    }

    func testMarkersNeverAppearAndEveryIdentityFieldIsUnknown() {
        let snapshot = markerSnapshot()
        let text = String(decoding: snapshot.encodedJSON(), as: UTF8.self)
        for marker in markers + ["MARKER", "studio", "example.com", "5550123"] {
            XCTAssertFalse(text.contains(marker), "\(marker) leaked")
        }
        XCTAssertEqual(snapshot.app.version, "unknown")
        XCTAssertEqual(snapshot.app.build, "unknown")
        XCTAssertEqual(snapshot.app.commit, "unknown")
        XCTAssertFalse(snapshot.app.dirty)
        XCTAssertEqual(snapshot.os.family, .unknown)
        XCTAssertEqual(snapshot.os.version, "unknown")
        XCTAssertEqual(snapshot.device.model, "unknown")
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
