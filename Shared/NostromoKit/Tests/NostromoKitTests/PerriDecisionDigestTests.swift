// NostromoKit — PerriDecisionDigestTests.swift
//
// What the phone signs when it answers one of Perri's decisions, against the daemon's goldens
// (`tests/fixtures/act/`). The signature posts a GitHub review under the operator's name, so what is
// signed must be what was shown. What these guard:
//   * the card digest and the review digest are the daemon's, byte for byte, for every golden;
//   * any change to what a card says or to a review's text changes the digest;
//   * the review as drawn loses nothing, hides nothing and signs what it drew;
//   * the signed decide verb carries the phone's OWN digests, never the frame's;
//   * the only answers are approve, request changes and leave. There is no merge.

import XCTest
@testable import NostromoKit

// MARK: - Fixtures (shared with PerriDecisionCardModelTests)

enum PerriDecisionFixtures {
    static var directory: URL {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url.appendingPathComponent("tests/fixtures/act", isDirectory: true)
    }

    static func data(_ file: String) throws -> Data {
        let url = directory.appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    static func object(_ file: String) throws -> [String: Any] { try actJSONObject(try data(file)) }

    static func files(prefix: String) throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: directory.path)
            .filter { $0.hasPrefix(prefix) && $0.hasSuffix(".json") }
            .sorted()
    }

    static func decodeCard(_ object: [String: Any]) throws -> PerriDeviceDecisionCard {
        try JSONDecoder().decode(PerriDeviceDecisionCard.self,
                                 from: try JSONSerialization.data(withJSONObject: object))
    }

    /// A golden card (`single`, `batch-3`, ...) with fields changed. With `rehash` the card's
    /// `card_digest` is made to match what it now says; without, it keeps the golden's.
    static func card(_ golden: String = "single", rehash: Bool = true,
                     _ edit: (inout [String: Any]) -> Void = { _ in }) throws -> PerriDeviceDecisionCard {
        var object = try XCTUnwrap(try Self.object("perri-card-digest-\(golden).json")["card"] as? [String: Any])
        edit(&object)
        if rehash {
            let unhashed = try decodeCard(object)
            object["card_digest"] = PerriDecisionDigest.digest(of: PerriDecisionDigest.cardBytes(unhashed))
        }
        return try decodeCard(object)
    }

    static func setReview(_ object: inout [String: Any], _ fields: [String: Any]) {
        var review = object["review"] as? [String: Any] ?? [:]
        review.merge(fields) { _, new in new }
        object["review"] = review
    }

    static func setPR(_ object: inout [String: Any], _ fields: [String: Any]) { setPR(&object, 0, fields) }

    static func setPR(_ object: inout [String: Any], _ index: Int, _ fields: [String: Any]) {
        var prs = object["prs"] as? [[String: Any]] ?? []
        prs[index].merge(fields) { _, new in new }
        object["prs"] = prs
    }

    /// The review text the Mac sends for the golden single card.
    static func goldenReview() throws -> PerriDeviceReviewText {
        let hosted = ServerMsg.decodeHosted(from: try data("server-perri-review-text.json"))
        guard case .perriReviewText(let frame) = hosted.msg, let review = frame.review else {
            XCTFail("the review text golden decoded as \(hosted.msg)")
            throw ActFixtureError.missing
        }
        return review
    }
}

// MARK: - Tests

@MainActor
final class PerriDecisionDigestTests: XCTestCase {

    private typealias Fx = PerriDecisionFixtures
    private typealias Review = PerriDeviceReviewText
    private typealias Comment = PerriDeviceReviewComment

    private let goldenCardDigest = "cOwp0KDkfQSyam5gzGqVIp7A3orwTt3zaAbX_d3JQSc"
    private let goldenReviewDigest = "SWV4VIsxEBis_-XeRCf_NlZd_KGk1OC5l_mtlmHkqYs"

    private func review(_ event: PerriDeviceReviewEvent = .requestChanges, body: String = "Please fix.",
                        comments: [Comment] = []) -> Review {
        Review(event: event, body: body, comments: comments)
    }

    private func comment(path: String = "src/retry.rs", line: Int = 42, side: PerriDeviceReviewSide = .right,
                         body: String = "This spins.") -> Comment {
        Comment(path: path, line: line, side: side, body: body)
    }

    private func digest(_ review: Review?) -> String {
        PerriDecisionDigest.digest(of: PerriDecisionDigest.reviewBytes(review))
    }

    private func wireReview(_ object: [String: Any]) throws -> Review {
        try JSONDecoder().decode(Review.self, from: try JSONSerialization.data(withJSONObject: object))
    }

    private func encodedObject(_ value: some Encodable) throws -> [String: Any] {
        try actJSONObject(try JSONEncoder().encode(value))
    }

    // MARK: - The goldens

    func testEveryCardDigestGoldenIsReproducedByteForByte() throws {
        let files = try Fx.files(prefix: "perri-card-digest-")
        XCTAssertGreaterThanOrEqual(files.count, 5)

        for file in files {
            let golden = try Fx.object(file)
            let card = try Fx.decodeCard(try XCTUnwrap(golden["card"] as? [String: Any], file))
            let expected = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(golden["bytes_b64"] as? String)), file)

            let bytes = PerriDecisionDigest.cardBytes(card)

            XCTAssertEqual(String(decoding: bytes, as: UTF8.self), String(decoding: expected, as: UTF8.self), file)
            XCTAssertEqual(bytes, expected, file)
            XCTAssertEqual(PerriDecisionDigest.digest(of: bytes), golden["digest"] as? String, file)
        }
    }

    func testEveryReviewDigestGoldenIsReproducedByteForByte() throws {
        let files = try Fx.files(prefix: "perri-review-digest-")
        XCTAssertGreaterThanOrEqual(files.count, 4)

        for file in files {
            let golden = try Fx.object(file)
            let review = try (golden["review"] as? [String: Any]).map(wireReview)
            let expected = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(golden["bytes_b64"] as? String)), file)

            let bytes = PerriDecisionDigest.reviewBytes(review)

            XCTAssertEqual(bytes, expected, file)
            XCTAssertEqual(PerriDecisionDigest.digest(of: bytes), golden["digest"] as? String, file)
        }
    }

    func testTheBareApprovalIsAnApprovalWithNoBodyAndNoComments() throws {
        let golden = try Fx.object("perri-review-digest-bare-approval.json")

        XCTAssertEqual(PerriDecisionDigest.bareApproval, Review(event: .approve, body: "", comments: []))
        XCTAssertEqual(digest(PerriDecisionDigest.bareApproval), golden["digest"] as? String)
    }

    // MARK: - Tampering

    func testChangingOneCharacterOfWhatACardSaysChangesItsDigestAndNoLongerMatches() throws {
        let changes: [(String, (inout [String: Any]) -> Void)] = [
            ("title", { Fx.setPR(&$0, ["title": "Retry the export uploaD"]) }),
            ("reasoning", { $0["reasoning"] = "The retry loop has no backoff, so an outage spins the worker!" }),
            ("author", { Fx.setPR(&$0, ["author": "dana-x"]) }),
            ("head sha", { Fx.setPR(&$0, ["head_sha": String(repeating: "a", count: 39) + "b"]) }),
        ]

        for (name, change) in changes {
            let card = try Fx.card(rehash: false, change)
            let model = PerriDecisionCardModel(PerriDecisionCardInput(
                host: "studio", card: card, device: "iPhone", now: Date(timeIntervalSince1970: 1_795_000_000)))

            XCTAssertNotEqual(PerriDecisionDigest.digest(of: PerriDecisionDigest.cardBytes(card)),
                              goldenCardDigest, name)
            XCTAssertNotEqual(model.localDigest, goldenCardDigest, name)
            XCTAssertFalse(model.digestMatches, name)
        }
    }

    func testAnUntouchedCardsLocalDigestMatches() throws {
        let model = PerriDecisionCardModel(PerriDecisionCardInput(
            host: "studio", card: try Fx.card(rehash: false), device: "iPhone",
            now: Date(timeIntervalSince1970: 1_795_000_000)))

        XCTAssertEqual(model.localDigest, goldenCardDigest)
        XCTAssertTrue(model.digestMatches)
    }

    func testChangingOneCharacterOfAReviewChangesItsDigestAsDrawn() throws {
        let original = review(comments: [comment()])
        let tampered: [(String, Review)] = [
            ("body", review(body: "Please fix!", comments: [comment()])),
            ("comment body", review(comments: [comment(body: "This spins!")])),
            ("path", review(comments: [comment(path: "src/retry.rz")])),
            ("line", review(comments: [comment(line: 43)])),
            ("side", review(comments: [comment(side: .left)])),
            ("event", review(.approve, comments: [comment()])),
            ("dropped comment", review()),
        ]
        let drawn = try XCTUnwrap(PerriReviewRendering(original)).digest

        for (name, changed) in tampered {
            XCTAssertNotEqual(try XCTUnwrap(PerriReviewRendering(changed), name).digest, drawn, name)
        }
    }

    // MARK: - The review as drawn

    private let awkwardTexts: [(name: String, text: String)] = [
        ("CRLF", "one\r\ntwo\r\n"),
        ("tabs", "\tindented\t\ttwice"),
        ("right-to-left override", "safe \u{202E}txt.exe"),
        ("ZWJ emoji", "ship it \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"),
        ("trailing newline", "last line\n"),
        ("only newlines", "\n\n"),
        ("blank lines", "a\n\n\nb"),
        ("leading and trailing spaces", "   padded   "),
        ("markdown", "# Title\n**bold** [link](https://example.invalid) <b>x</b>"),
        ("decomposed accent", "cafe\u{0301}"),
        ("empty", ""),
    ]

    func testTheDrawnBodyPutsBackByteForByte() throws {
        for (name, text) in awkwardTexts {
            let drawn = try XCTUnwrap(PerriReviewRendering(review(body: text)), name)

            let back = drawn.body.map(\.original).joined(separator: "\n")

            XCTAssertEqual(Data(back.utf8), Data(text.utf8), name)
        }
    }

    func testTheDrawnCommentsPutBackByteForByte() throws {
        for (name, text) in awkwardTexts {
            let drawn = try XCTUnwrap(PerriReviewRendering(review(comments: [comment(body: text)])), name)

            let back = try XCTUnwrap(drawn.comments.first, name).lines.map(\.original).joined(separator: "\n")

            XCTAssertEqual(Data(back.utf8), Data(text.utf8), name)
        }
    }

    func testTheDigestOfTheDrawingIsTheDigestOfTheReviewAsSent() throws {
        for (name, text) in awkwardTexts {
            let sent = review(body: text, comments: [comment(body: text)])

            XCTAssertEqual(try XCTUnwrap(PerriReviewRendering(sent), name).digest, digest(sent), name)
        }
        XCTAssertEqual(try XCTUnwrap(PerriReviewRendering(try Fx.goldenReview())).digest, goldenReviewDigest)
    }

    func testAnEmptyBodyDrawsNoBodyLines() throws {
        let drawn = try XCTUnwrap(PerriReviewRendering(review(.approve, body: "")))

        XCTAssertEqual(drawn.body.count, 0)
        XCTAssertEqual(drawn.event, .approve)
    }

    func testHiddenAndDirectionChangingCharactersAreDrawnAsVisibleTokens() throws {
        let cases: [(String, String)] = [
            ("a\u{202E}b", "a\u{27E8}U+202E RLO\u{27E9}b"),
            ("a\u{200B}b", "a\u{27E8}U+200B ZWSP\u{27E9}b"),
            ("a\u{200D}b", "a\u{27E8}U+200D ZWJ\u{27E9}b"),
            ("a\tb", "a\u{27E8}tab\u{27E9}b"),
            ("a\rb", "a\u{27E8}CR\u{27E9}b"),
        ]

        for (text, expected) in cases {
            let drawn = try XCTUnwrap(PerriReviewRendering(review(body: text)))

            XCTAssertEqual(drawn.body.map(\.text), [expected])
        }
    }

    func testACRLFBodyIsSplitAtTheLineFeedAndShowsTheCarriageReturn() throws {
        let drawn = try XCTUnwrap(PerriReviewRendering(review(body: "one\r\ntwo")))

        XCTAssertEqual(drawn.body.map(\.text), ["one\u{27E8}CR\u{27E9}", "two"])
    }

    func testNoRawDirectionOverrideIsDrawnAnywhereNotEvenFromAPath() throws {
        let hostile = review(body: "x\u{202E}y",
                             comments: [comment(path: "src/\u{202E}sr.exe", body: "z\u{202E}")])

        let drawn = try XCTUnwrap(PerriReviewRendering(hostile))

        for line in drawn.shownLines {
            XCTAssertFalse(line.unicodeScalars.contains("\u{202E}"), line.debugDescription)
        }
        XCTAssertEqual(drawn.digest, digest(hostile), "the path is signed as sent, whatever is drawn")
    }

    func testFenceLinesAndTheLinesInsideThemAreCode() throws {
        let body = "before\n```rust\nlet x = 1;\n\n```\nafter"

        let drawn = try XCTUnwrap(PerriReviewRendering(review(body: body, comments: [comment(body: body)])))

        let expected = [false, true, true, true, true, false]
        XCTAssertEqual(drawn.body.map(\.isCode), expected)
        XCTAssertEqual(drawn.comments.first?.lines.map(\.isCode), expected)
    }

    func testALongReviewIsDrawnInFull() throws {
        let longLine = String(repeating: "x", count: 20_000) + "END"
        let manyLines = (1...600).map { "line \($0)" }.joined(separator: "\n")
        let comments = (1...40).map { comment(line: $0, body: "comment \($0)") }

        let drawn = try XCTUnwrap(PerriReviewRendering(
            review(body: longLine + "\n" + manyLines, comments: comments)))

        XCTAssertEqual(drawn.body.count, 601)
        XCTAssertEqual(drawn.body.first?.text, longLine)
        XCTAssertEqual(drawn.body.last?.text, "line 600")
        XCTAssertEqual(drawn.comments.count, 40)
        XCTAssertEqual(drawn.comments.last?.lines.map(\.text), ["comment 40"])
    }

    func testEachCommentIsHeadedByItsPathLineAndSide() throws {
        let drawn = try XCTUnwrap(PerriReviewRendering(try Fx.goldenReview()))

        XCTAssertEqual(drawn.comments.map(\.header),
                       ["src/retry.rs:42 (new side)", "src/retry.rs:7 (old side)"])
    }

    func testThePagedLinesAreTheBodyThenEachCommentsHeaderAndLines() throws {
        let drawn = try XCTUnwrap(PerriReviewRendering(review(
            body: "one\ntwo", comments: [comment(body: "a\nb"), comment(line: 7, side: .left, body: "c")])))

        XCTAssertEqual(drawn.shownLines, ["one", "two",
                                          "src/retry.rs:42 (new side)", "a", "b",
                                          "src/retry.rs:7 (old side)", "c"])
    }

    func testAReviewWithAWordThisBuildDoesNotKnowIsNotDrawn() {
        XCTAssertNil(PerriReviewRendering(review(.unknown)))
        XCTAssertNil(PerriReviewRendering(review(comments: [comment(), comment(side: .unknown)])))
    }

    // MARK: - The review text on the wire

    private func frame(_ object: [String: Any]) throws -> PerriDeviceReviewTextFrame {
        let hosted = ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
        XCTAssertEqual(hosted.host, "mac-b")
        guard case .perriReviewText(let frame) = hosted.msg else {
            XCTFail("expected perri_review_text, got \(hosted.msg)")
            throw ActFixtureError.missing
        }
        return frame
    }

    func testTheReviewTextGoldenDecodesEveryWord() throws {
        let decoded = try frame(try Fx.object("server-perri-review-text.json"))

        XCTAssertEqual(decoded.decisionId, "AbCdEfGhIjKlMnOpQrStUv")
        XCTAssertNil(decoded.withheld)
        XCTAssertEqual(decoded.review, Review(
            event: .requestChanges, body: "The retry loop has no backoff; please add one.",
            comments: [
                Comment(path: "src/retry.rs", line: 42, side: .right, body: "This spins when the API is down."),
                Comment(path: "src/retry.rs", line: 7, side: .left, body: "Nit: the old constant can go."),
            ]))
    }

    func testEveryWithheldReasonDecodesWithNoText() throws {
        let golden = try Fx.object("server-perri-review-text-withheld.json")
        let expected: [String: PerriDeviceReviewWithheld] = [
            "protected": .protected, "secret": .secret, "too_long": .tooLong, "not_open": .notOpen,
            "perri_off": .perriOff, "not_accepted": .notAccepted,
        ]
        XCTAssertEqual(Set(golden.keys), Set(expected.keys))

        for (name, reason) in expected {
            let decoded = try frame(try XCTUnwrap(golden[name] as? [String: Any], name))

            XCTAssertEqual(decoded.withheld, reason, name)
            XCTAssertNil(decoded.review, name)
        }
    }

    func testAWithheldWordThisBuildDoesNotKnowIsUnknown() throws {
        var object = try Fx.object("server-perri-review-text.json")
        object["review"] = NSNull()
        object["withheld"] = "classified"

        XCTAssertEqual(try frame(object).withheld, .unknown)
    }

    func testAskingForTheTextSendsOnlyTheHostAndTheDecision() throws {
        let object = try encodedObject(ClientPerriReviewRead(host: "mac-b", decisionId: "AbCdEfGhIjKlMnOpQrStUv"))

        XCTAssertTrue(NSDictionary(dictionary: object).isEqual(to: [
            "type": "perri_review_read", "host": "mac-b", "decision_id": "AbCdEfGhIjKlMnOpQrStUv",
        ]), "\(object)")
    }

    func testAPairedDeviceWithActMaySendTheDecideVerbAndTheTextRead() {
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_act_perri_decide"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("perri_review_read"))
        XCTAssertEqual(OutboundPolicy.actDeviceTypes.count, 12)
    }

    // MARK: - The only answers

    func testThereAreExactlyThreeAnswersAndNoneOfThemMerges() {
        XCTAssertEqual(PerriDecideAnswer.allCases.map(\.rawValue).sorted(),
                       ["approve", "leave", "request_changes"])
        XCTAssertNil(PerriDecideAnswer(rawValue: "merge"))
    }

    func testAWireAnswerThisBuildDoesNotKnowCanNotBeAnswered() {
        XCTAssertNil(PerriDecideAnswer(PerriDeviceAnswer.unknown))
        XCTAssertEqual(PerriDecideAnswer(PerriDeviceAnswer.approve), .approve)
        XCTAssertEqual(PerriDecideAnswer(PerriDeviceAnswer.requestChanges), .requestChanges)
        XCTAssertEqual(PerriDecideAnswer(PerriDeviceAnswer.leave), .leave)
    }

    // MARK: - The decide verb and its signed bytes

    func testTheDecideFrameHasExactlyTheGoldensKeysAndValues() throws {
        let golden = try Fx.object("client-device-act-perri-decide.json")
        let proof = try XCTUnwrap(golden["proof"] as? [String: Any])
        func string(_ key: String) throws -> String { try XCTUnwrap(golden[key] as? String, key) }
        let message = ClientDeviceActPerriDecide(
            host: try string("host"), decisionId: try string("decision_id"), cardDigest: try string("card_digest"),
            reviewDigest: try string("review_digest"), nonce: try string("nonce"), answer: .requestChanges,
            proof: ActProofWire(actionId: try XCTUnwrap(proof["action_id"] as? String),
                                createdAtMs: try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value),
                                sig: try XCTUnwrap(proof["sig"] as? String)))

        let object = try encodedObject(message)

        XCTAssertEqual(Set(object.keys), Set(golden.keys), "no field for text, a prompt or a merge")
        XCTAssertTrue(NSDictionary(dictionary: object).isEqual(to: golden), "\(object)")
    }

    func testTheSignedBodyHashAndBytesAreTheDaemonsGolden() throws {
        let golden = try Fx.object("perri-decide-signed-bytes.json")
        func string(_ key: String) throws -> String { try XCTUnwrap(golden[key] as? String, key) }

        let body = ActProof.perriDecideBody(
            decisionId: "AbCdEfGhIjKlMnOpQrStUv", cardDigest: goldenCardDigest, reviewDigest: goldenReviewDigest,
            answer: .requestChanges, nonce: "n0Nc3-n0Nc3_n0Nc3-n0Nc")

        XCTAssertEqual(body, Data(try string("body").utf8))
        XCTAssertEqual(ActProof.bodyHash(body), try string("body_sha256"))
        XCTAssertEqual(ActKind.perriDecide.rawValue, try string("kind"))
        XCTAssertEqual(ActProof.perriQueueTag, try string("tag"))
        let bytes = try ActProof.actionBytes(
            kind: .perriDecide, deviceId: try string("device_id"), host: try string("host"),
            tag: try string("tag"), actionId: try string("action_id"),
            createdAtMs: try XCTUnwrap((golden["created_at_ms"] as? NSNumber)?.uint64Value), body: body)
        XCTAssertEqual(bytes, actBase64urlDecode(try string("bytes_b64")))
    }

    private func goldenModel(reading: PerriReviewReading?,
                             cardDigestInFrame: String? = nil) throws -> PerriDecisionCardModel {
        let card = try Fx.card(rehash: false) { object in
            if let cardDigestInFrame { object["card_digest"] = cardDigestInFrame }
        }
        return PerriDecisionCardModel(PerriDecisionCardInput(
            host: "mac-b", card: card, device: "iPhone", reading: reading,
            now: Date(timeIntervalSince1970: 1_795_000_000)))
    }

    private func goldenReading() throws -> PerriReviewReading {
        let drawn = try XCTUnwrap(PerriReviewRendering(try Fx.goldenReview()))
        return PerriReviewReading(event: drawn.event, digest: drawn.digest, isRead: true)
    }

    /// Signs, then checks the frame and that the signature covers exactly `reviewDigest` and the golden
    /// card's own digest.
    private func assertSigned(_ answer: PerriDecideAnswer, model: PerriDecisionCardModel, reviewDigest: String,
                              file: StaticString = #filePath, line: UInt = #line) throws {
        let rig = ActRig()

        let envelope = try rig.client.signPerriDecide(card: model, answer: answer, host: "mac-b",
                                                      signer: rig.ownSigner)

        XCTAssertEqual(envelope.kind, .perriDecide, file: file, line: line)
        XCTAssertEqual(envelope.host, "mac-b", file: file, line: line)
        XCTAssertEqual(envelope.tag, "perri", file: file, line: line)
        XCTAssertEqual(envelope.createdAtMs, rig.clock.createdAtMs(), file: file, line: line)
        guard case .perriDecide(let message) = envelope.message else {
            return XCTFail("a decision was built as \(envelope.message)", file: file, line: line)
        }
        let object = try encodedObject(message)
        XCTAssertEqual(object["type"] as? String, "device_act_perri_decide", file: file, line: line)
        XCTAssertEqual(object["host"] as? String, "mac-b", file: file, line: line)
        XCTAssertEqual(object["decision_id"] as? String, "AbCdEfGhIjKlMnOpQrStUv", file: file, line: line)
        XCTAssertEqual(object["nonce"] as? String, "n0Nc3-n0Nc3_n0Nc3-n0Nc", file: file, line: line)
        XCTAssertEqual(object["answer"] as? String, answer.rawValue, file: file, line: line)
        XCTAssertEqual(object["card_digest"] as? String, goldenCardDigest, file: file, line: line)
        XCTAssertEqual(object["review_digest"] as? String, reviewDigest, file: file, line: line)
        let proof = try XCTUnwrap(object["proof"] as? [String: Any], file: file, line: line)
        XCTAssertEqual(proof["action_id"] as? String, envelope.actionId, file: file, line: line)
        let body = ActProof.perriDecideBody(
            decisionId: "AbCdEfGhIjKlMnOpQrStUv", cardDigest: goldenCardDigest, reviewDigest: reviewDigest,
            answer: answer, nonce: "n0Nc3-n0Nc3_n0Nc3-n0Nc")
        let bytes = try ActProof.actionBytes(
            kind: .perriDecide, deviceId: rig.credential.deviceId, host: "mac-b", tag: "perri",
            actionId: envelope.actionId, createdAtMs: envelope.createdAtMs, body: body)
        XCTAssertTrue(actVerifies(signature: try XCTUnwrap(proof["sig"] as? String), over: bytes,
                                  publicKeyX963: rig.publicKeyX963), file: file, line: line)
        XCTAssertTrue(rig.transport.sent.isEmpty, "signing sends nothing", file: file, line: line)
    }

    func testRequestingChangesSignsTheDigestOfTheReviewThatWasRead() throws {
        try assertSigned(.requestChanges, model: try goldenModel(reading: try goldenReading()),
                         reviewDigest: goldenReviewDigest)
    }

    func testABareApprovalAndALeaveSignTheirFixedDigestsWithNothingRead() throws {
        let bare = try XCTUnwrap(try Fx.object("perri-review-digest-bare-approval.json")["digest"] as? String)
        let none = try XCTUnwrap(try Fx.object("perri-review-digest-leave.json")["digest"] as? String)

        try assertSigned(.approve, model: try goldenModel(reading: nil), reviewDigest: bare)
        try assertSigned(.leave, model: try goldenModel(reading: nil), reviewDigest: none)
    }

    func testTheSignatureCoversTheCardAsThePhoneReadsItNeverTheFramesDigest() throws {
        let lying = String(repeating: "A", count: 43)
        let model = try goldenModel(reading: try goldenReading(), cardDigestInFrame: lying)

        try assertSigned(.requestChanges, model: model, reviewDigest: goldenReviewDigest)
    }

    func testATextAnswerWithNothingReadCanNotBeSigned() throws {
        let rig = ActRig()
        let model = try goldenModel(reading: nil)

        XCTAssertThrowsError(try rig.client.signPerriDecide(card: model, answer: .requestChanges, host: "mac-b",
                                                            signer: rig.ownSigner)) { error in
            XCTAssertEqual(error as? ActSignError, .notReviewed)
        }
        XCTAssertTrue(rig.transport.sent.isEmpty)
    }
}
