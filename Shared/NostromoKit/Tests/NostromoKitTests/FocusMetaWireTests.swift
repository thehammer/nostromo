// NostromoKit — FocusMetaWireTests.swift
//
// Golden JSON for a focus frame as a personal host serves it. Mutation: rename the
// "label" CodingKey (or drop it) -> the label test fails; make it required -> the
// no-label test fails (an older daemon must keep decoding).

import XCTest
@testable import NostromoKit

final class FocusMetaWireTests: XCTestCase {

    private func decode(_ json: String) throws -> FocusMeta {
        try JSONDecoder().decode(FocusMeta.self, from: Data(json.utf8))
    }

    func testAPersonalHostFocusDecodesLabelAndSessionSummary() throws {
        let f = try decode("""
        {"tag":"cody-9F2A4C1E","display_name":"Hotfix","agent_name":"cody",
         "project_name":"admin-portal","project_path":"/Users/hammer/Code/admin-portal",
         "org":"Carefeed","is_built_in":false,
         "session_summary":"Fixing the login redirect","label":"ABC-123"}
        """)
        XCTAssertEqual(f.tag, "cody-9F2A4C1E")
        XCTAssertEqual(f.displayName, "Hotfix")
        XCTAssertEqual(f.agentName, "cody")
        XCTAssertEqual(f.projectName, "admin-portal")
        XCTAssertEqual(f.org, "Carefeed")
        XCTAssertFalse(f.isBuiltIn)
        XCTAssertEqual(f.sessionSummary, "Fixing the login redirect")
        XCTAssertEqual(f.label, "ABC-123")
    }

    func testAFocusWithoutALabelKeyDecodesLabelAsNil() throws {
        let f = try decode("""
        {"tag":"7f3a9c2e1b4d","display_name":"Cody","agent_name":"cody",
         "project_name":"admin-portal","org":"Carefeed","is_built_in":false}
        """)
        XCTAssertNil(f.label)
        XCTAssertNil(f.sessionSummary)
        XCTAssertEqual(f.tag, "7f3a9c2e1b4d")
    }

    func testAnExplicitNullLabelDecodesAsNil() throws {
        let f = try decode("""
        {"tag":"t","display_name":"Cody","agent_name":"cody","is_built_in":false,"label":null}
        """)
        XCTAssertNil(f.label)
    }

    /// End to end: a decoded labelled frame names the row on the phone.
    func testADecodedLabelledFrameNamesTheRow() throws {
        let f = try decode("""
        {"tag":"cody-9F2A4C1E","display_name":"Hotfix","agent_name":"cody",
         "project_name":"admin-portal","org":"Carefeed","is_built_in":false,
         "session_summary":"Fixing the\\nlogin redirect","label":"ABC-123"}
        """)
        let rows = buildFocusRows([f])
        guard case let .focus(_, label, secondary, _)? = rows.last else {
            return XCTFail("expected a focus row, got \(rows)")
        }
        XCTAssertEqual(label, "ABC-123")
        XCTAssertEqual(secondary, "Fixing the login redirect")
    }
}
