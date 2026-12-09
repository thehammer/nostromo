// NostromoKit — ApprovalLinkTests.swift
//
// The `nostromo://approval?host=<h>[&tag=<t>]` link (device approvals, slice 2). It only names where to
// look: the host of a session whose approval waits and, optionally, that session's focus tag. Parsing
// is strict like `PairLink`: a malformed link is `nil`, so it does nothing. Links are built with
// `URLComponents`, so every value is percent-encoded the way a real link would be.

import XCTest
@testable import NostromoKit

final class ApprovalLinkTests: XCTestCase {

    // MARK: Helpers

    private func link(scheme: String = "nostromo", host linkHost: String = "approval",
                      _ items: [(String, String?)]) -> URL {
        var components = URLComponents()
        components.scheme = scheme
        components.host = linkHost
        components.queryItems = items.map { URLQueryItem(name: $0.0, value: $0.1) }
        return components.url!
    }

    private func assertRefused(_ url: URL, _ label: String = "", file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertNil(ApprovalLink.parse(url), "\(label) \(url)", file: file, line: line)
    }

    // MARK: - Valid

    func testAHostAloneIsAnApprovalLinkWithNoTag() {
        XCTAssertEqual(ApprovalLink.parse(link([("host", "sendai")])), ApprovalLink(host: "sendai", tag: nil))
    }

    func testAHostAndATagAreBothRead() {
        XCTAssertEqual(ApprovalLink.parse(link([("host", "sendai"), ("tag", "claudia-7f3a9c")])),
                       ApprovalLink(host: "sendai", tag: "claudia-7f3a9c"))
    }

    func testTheOrderOfTheKeysDoesNotMatterAndUnknownKeysAreIgnored() {
        XCTAssertEqual(ApprovalLink.parse(link([("tag", "t1"), ("future", "x"), ("host", "kobe")])),
                       ApprovalLink(host: "kobe", tag: "t1"))
    }

    func testTheSchemeAndHostOfTheLinkAreCaseInsensitive() throws {
        let url = try XCTUnwrap(URL(string: "NOSTROMO://Approval?host=sendai&tag=t1"))
        XCTAssertEqual(ApprovalLink.parse(url), ApprovalLink(host: "sendai", tag: "t1"))
    }

    func testTheLongestHostAndTheLongestTagAreAccepted() {
        let host = "a" + String(repeating: "b", count: 15)          // 16 bytes
        let tag = String(repeating: "t", count: 64)                 // 64 bytes
        XCTAssertEqual(ApprovalLink.parse(link([("host", host), ("tag", tag)])), ApprovalLink(host: host, tag: tag))
    }

    func testEveryCharacterAFocusTagMayHoldIsAccepted() {
        for tag in ["claudia-7f3a9c", "A_b.c-D9", "..a", "a..", "1", "x.y.z", "UPPER_lower-123"] {
            XCTAssertEqual(ApprovalLink.parse(link([("host", "sendai"), ("tag", tag)]))?.tag, tag, tag)
        }
    }

    func testAHostMayHoldDigitsAndHyphensAfterItsFirstLetter() {
        for host in ["a", "sendai", "kobe2", "tokyo-2", "a-"] {
            XCTAssertEqual(ApprovalLink.parse(link([("host", host)]))?.host, host, host)
        }
    }

    // MARK: - Malformed hosts

    func testALinkWithoutAHostIsRefused() {
        assertRefused(link([]), "no query")
        assertRefused(link([("tag", "t1")]), "tag only")
        assertRefused(link([("host", "")]), "empty host")
        assertRefused(link([("host", nil)]), "host with no value")
    }

    func testAHostThatIsNotALowercaseLabelIsRefused() {
        let tooLong = "a" + String(repeating: "b", count: 16)       // 17 bytes
        for host in ["Sendai", "SENDAI", "1sendai", "-sendai", "send_ai", "send.ai", "sendai.local",
                     tooLong, "send ai", "sendaï", "../x", "a/b"] {
            assertRefused(link([("host", host)]), host)
            assertRefused(link([("host", host), ("tag", "t1")]), host)
        }
    }

    // MARK: - Malformed tags

    func testATagThatIsEmptyIsRefusedNotTreatedAsAbsent() {
        assertRefused(link([("host", "sendai"), ("tag", "")]), "empty tag")
        assertRefused(link([("host", "sendai"), ("tag", nil)]), "tag with no value")
    }

    func testATagWithACharacterOutsideTheAllowedSetIsRefused() {
        for tag in ["a b", "a/b", "a\\b", "a:b", "a?b", "a#b", "a&b", "a=b", "a%b", "tag\n", "tág", "a\u{0}b",
                    "../etc", "a;b", "<b>"] {
            assertRefused(link([("host", "sendai"), ("tag", tag)]), tag)
        }
    }

    func testATagLongerThan64BytesIsRefused() {
        assertRefused(link([("host", "sendai"), ("tag", String(repeating: "t", count: 65))]), "65 ASCII bytes")
        // 33 two-byte characters are 66 bytes: the bound is bytes, not characters (and they are not allowed anyway).
        assertRefused(link([("host", "sendai"), ("tag", String(repeating: "é", count: 33))]), "multi-byte")
    }

    func testTheTagsThatNameADirectoryAreRefused() {
        assertRefused(link([("host", "sendai"), ("tag", ".")]), "dot")
        assertRefused(link([("host", "sendai"), ("tag", "..")]), "dot dot")
    }

    // MARK: - Ambiguity and identity

    func testARepeatedKeyIsRefusedRatherThanPickingOne() {
        assertRefused(link([("host", "sendai"), ("host", "kobe")]), "host twice")
        assertRefused(link([("host", "sendai"), ("tag", "a"), ("tag", "b")]), "tag twice")
        assertRefused(link([("host", "sendai"), ("tag", "a"), ("tag", "a")]), "same tag twice")
    }

    func testOnlyTheApprovalHostOfTheNostromoSchemeIsAnApprovalLink() throws {
        assertRefused(link(scheme: "https", [("host", "sendai")]), "https")
        assertRefused(link(scheme: "nostromo2", [("host", "sendai")]), "other scheme")
        assertRefused(link(host: "pair", [("host", "sendai")]), "pair host")
        assertRefused(link(host: "approvals", [("host", "sendai")]), "approvals host")
        assertRefused(try XCTUnwrap(URL(string: "nostromo:approval?host=sendai")), "no authority")
    }

    func testAPairLinkIsNotAnApprovalLinkAndAnApprovalLinkIsNotAPairLink() {
        let pair = link(host: "pair", [("v", "1"), ("host", "sendai"), ("port", "47101"), ("code", "123456")])
        XCTAssertNil(ApprovalLink.parse(pair))
        let approval = link([("host", "sendai"), ("tag", "claudia-7f3a9c")])
        guard case .failure = PairLink.parse(approval) else {
            return XCTFail("an approval link must never pair a device")
        }
    }
}
