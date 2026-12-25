// NostromoKit — SendImagesTests.swift
//
// The wire of a send that carries pictures, against the frames the daemon's own code wrote
// (`tests/fixtures/act/`), and the words around it. What these guard:
//   * the signed bytes: the body of a send with pictures, and the canonical bytes around it, are
//     byte for byte the daemon's `send-images-signed-bytes.json`; a signature made by the phone
//     verifies over them, and over nothing else (a different picture is a different body);
//   * the frame: a send with pictures is the daemon's `client-device-act-send-images.json` (the
//     photo, pasted and app screen cases), a send with none is byte for byte today's
//     `client-device-act-send-text-only.json` (kind send, no `images` key at all);
//   * an envelope can give up its picture bytes and stay the same action;
//   * what the host says: the gate's limits, a turn's picture count (absent is none), and the three
//     refusals, each with its own exact words;
//   * the chat store keeps the limits of the latest gate it was told.

import XCTest
import CryptoKit
import Combine
@testable import NostromoKit

@MainActor
final class SendImagesTests: XCTestCase {

    // MARK: - Helpers

    private func golden() throws -> [String: Any] {
        try ApprovalCardFixtures.object("send-images-signed-bytes.json")
    }

    /// The pictures of the golden, as the phone would hold them.
    private func goldenImages() throws -> [PreparedImage] {
        let images = try XCTUnwrap(try golden()["images"] as? [[String: Any]])
        return try images.map { item in
            let data = try XCTUnwrap(Data(base64Encoded: try XCTUnwrap(item["data"] as? String)))
            let source = try XCTUnwrap(ImageSource(rawValue: try XCTUnwrap(item["source"] as? String)))
            return PreparedImage(data: data, mediaType: try XCTUnwrap(item["media_type"] as? String), source: source,
                                 pixelWidth: 1, pixelHeight: 1, thumbnail: ImageFixtures.pixelImage())
        }
    }

    private func goldenText() throws -> String { try XCTUnwrap(try golden()["text"] as? String) }

    /// An envelope signed by a fresh rig, sent, and the frame it put on the wire.
    private func sent(_ rig: ActRig, host: String = "kobe", tag: String = "cody-1", text: String,
                      images: [PreparedImage]) async throws -> (envelope: ActEnvelope, frame: [String: Any]) {
        await rig.unlock()
        let envelope = try rig.client.signSend(host: host, tag: tag, text: text, images: images, signer: rig.ownSigner)
        XCTAssertNil(rig.client.transmit(envelope))
        return (envelope, try XCTUnwrap(rig.transport.sent.last))
    }

    private func without(_ key: String, in object: [String: Any]) -> NSDictionary {
        var copy = object
        copy.removeValue(forKey: key)
        return NSDictionary(dictionary: copy)
    }

    private func proofFields(_ frame: [String: Any]) throws -> (id: String, at: UInt64, sig: String) {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return (try XCTUnwrap(proof["action_id"] as? String),
                try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value),
                try XCTUnwrap(proof["sig"] as? String))
    }

    // MARK: - The signed bytes

    func testTheKindOfASendWithPicturesIsSendImages() {
        XCTAssertEqual(ActKind.sendImages.rawValue, "send_images")
    }

    func testThePicturesOfTheGoldenKeepTheirSizesAndDigests() throws {
        let images = try goldenImages()

        XCTAssertEqual(images.map(\.byteCount), [72, 57])
        XCTAssertEqual(images.map(\.sha256), ["TUTAfPYvYe_cT-DqEmAxvJWFhfk04O-MHH0rrKgprq4",
                                              "20fgSvn1fFzMDetlFrJPi8ZCyskJnOo4Ho41EFf7bKs"])
        XCTAssertEqual(images.map(\.source), [.appScreen, .photo])
    }

    func testTheBodyOfASendWithPicturesIsTheDaemonsBody() throws {
        let gold = try golden()
        let expected = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(gold["body_b64"] as? String)))

        let body = ActProof.sendImagesBody(text: try goldenText(), images: try goldenImages())

        XCTAssertEqual(body, expected)
        XCTAssertEqual(ActProof.bodyHash(body), gold["body_sha256"] as? String)
    }

    func testTheBodyIsTheVersionedCountThenOneLinePerPictureThenTheText() throws {
        let body = ActProof.sendImagesBody(text: "Two of these", images: try goldenImages())

        let lines = try XCTUnwrap(String(data: body, encoding: .utf8)).components(separatedBy: "\n")

        XCTAssertEqual(lines, [
            "nostromo-act-send-images/1",
            "2",
            "image/png\tapp_screen\t72\tTUTAfPYvYe_cT-DqEmAxvJWFhfk04O-MHH0rrKgprq4",
            "image/jpeg\tphoto\t57\t20fgSvn1fFzMDetlFrJPi8ZCyskJnOo4Ho41EFf7bKs",
            "Two of these",
        ])
    }

    func testTheCanonicalBytesOfASendWithPicturesAreTheDaemonsBytes() throws {
        let gold = try golden()
        let expected = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(gold["bytes_b64"] as? String)))

        let bytes = try ActProof.actionBytes(
            kind: .sendImages, deviceId: try XCTUnwrap(gold["device_id"] as? String),
            host: try XCTUnwrap(gold["host"] as? String), tag: try XCTUnwrap(gold["tag"] as? String),
            actionId: try XCTUnwrap(gold["action_id"] as? String),
            createdAtMs: try XCTUnwrap((gold["created_at_ms"] as? NSNumber)?.uint64Value),
            body: ActProof.sendImagesBody(text: try goldenText(), images: try goldenImages()))

        XCTAssertEqual(bytes, expected)
    }

    func testTheSignatureOfASendWithPicturesVerifiesOverTheDaemonsBytesAndOverNothingElse() async throws {
        let rig = ActRig()
        let images = try goldenImages()
        let (envelope, frame) = try await sent(rig, host: "kobe", text: try goldenText(), images: images)
        XCTAssertEqual(envelope.kind, .sendImages)
        let proof = try proofFields(frame)

        func bytes(images: [PreparedImage], text: String) throws -> Data {
            try ActProof.actionBytes(kind: .sendImages, deviceId: rig.credential.deviceId, host: "kobe", tag: "cody-1",
                                     actionId: proof.id, createdAtMs: proof.at,
                                     body: ActProof.sendImagesBody(text: text, images: images))
        }
        XCTAssertTrue(actVerifies(signature: proof.sig, over: try bytes(images: images, text: try goldenText()),
                                  publicKeyX963: rig.publicKeyX963))

        var changed = images[1].data
        changed[changed.startIndex] ^= 0xFF
        let other = PreparedImage(data: changed, mediaType: images[1].mediaType, source: images[1].source,
                                  pixelWidth: 1, pixelHeight: 1, thumbnail: ImageFixtures.pixelImage())
        XCTAssertFalse(actVerifies(signature: proof.sig, over: try bytes(images: [images[0], other], text: try goldenText()),
                                   publicKeyX963: rig.publicKeyX963), "a different picture is a different body")
        XCTAssertFalse(actVerifies(signature: proof.sig, over: try bytes(images: [images[1], images[0]], text: try goldenText()),
                                   publicKeyX963: rig.publicKeyX963), "the order is signed")
        XCTAssertFalse(actVerifies(signature: proof.sig, over: try bytes(images: images, text: "Another text"),
                                   publicKeyX963: rig.publicKeyX963), "the text is signed")
        XCTAssertFalse(actVerifies(signature: proof.sig,
                                   over: try ActProof.actionBytes(kind: .send, deviceId: rig.credential.deviceId,
                                                                  host: "kobe", tag: "cody-1", actionId: proof.id,
                                                                  createdAtMs: proof.at,
                                                                  body: ActProof.sendBody(text: try goldenText())),
                                   publicKeyX963: rig.publicKeyX963), "it is not a text-only send's signature")
    }

    // MARK: - The frame

    func testASendWithPicturesIsTheDaemonsFrameForEachSource() throws {
        let fixture = try ApprovalCardFixtures.object("client-device-act-send-images.json")
        XCTAssertEqual(Set(fixture.keys), ["photo", "pasted", "app_screen"])

        for (name, value) in fixture {
            let frame = try XCTUnwrap(value as? [String: Any], name)
            let proof = try proofFields(frame)
            let images = try XCTUnwrap(frame["images"] as? [[String: Any]], name).map {
                ClientDeviceActImage(mediaType: $0["media_type"] as? String ?? "", source: $0["source"] as? String ?? "",
                                     data: $0["data"] as? String ?? "")
            }
            let message = ClientDeviceActSend(host: try XCTUnwrap(frame["host"] as? String),
                                              tag: try XCTUnwrap(frame["tag"] as? String),
                                              text: try XCTUnwrap(frame["text"] as? String), images: images,
                                              proof: ActProofWire(actionId: proof.id, createdAtMs: proof.at, sig: proof.sig))

            let encoded = try actJSONObject(try JSONEncoder().encode(message))

            XCTAssertEqual(NSDictionary(dictionary: encoded), NSDictionary(dictionary: frame), name)
        }
    }

    func testThePhonesOwnFrameForEachSourceIsTheDaemonsExceptForItsProof() async throws {
        let fixture = try ApprovalCardFixtures.object("client-device-act-send-images.json")

        for (name, value) in fixture {
            let rig = ActRig()
            let expected = try XCTUnwrap(value as? [String: Any], name)
            let wireImages = try XCTUnwrap(expected["images"] as? [[String: Any]], name)
            let pictures = try wireImages.map { item in
                PreparedImage(data: try XCTUnwrap(Data(base64Encoded: try XCTUnwrap(item["data"] as? String))),
                              mediaType: try XCTUnwrap(item["media_type"] as? String),
                              source: try XCTUnwrap(ImageSource(rawValue: try XCTUnwrap(item["source"] as? String))),
                              pixelWidth: 1, pixelHeight: 1, thumbnail: ImageFixtures.pixelImage())
            }

            let (_, frame) = try await sent(rig, text: try XCTUnwrap(expected["text"] as? String), images: pictures)

            XCTAssertEqual(without("proof", in: frame), without("proof", in: expected), name)
            XCTAssertEqual(Set(try XCTUnwrap(frame["proof"] as? [String: Any]).keys), ["action_id", "created_at_ms", "sig"], name)
        }
    }

    func testASendWithNoPicturesIsByteForByteTheTextOnlySendOfBefore() throws {
        let fixture = try ApprovalCardFixtures.object("client-device-act-send-text-only.json")
        let proof = try proofFields(fixture)
        let message = ClientDeviceActSend(host: try XCTUnwrap(fixture["host"] as? String),
                                          tag: try XCTUnwrap(fixture["tag"] as? String),
                                          text: try XCTUnwrap(fixture["text"] as? String),
                                          proof: ActProofWire(actionId: proof.id, createdAtMs: proof.at, sig: proof.sig))
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]

        let ours = try encoder.encode(message)

        XCTAssertEqual(ours, try JSONSerialization.data(withJSONObject: fixture, options: [.sortedKeys]))
        XCTAssertNil(try actJSONObject(ours)["images"], "no images key, not an empty one")
    }

    func testThePhonesTextOnlySendIsKindSendWithNoImagesKeyAndTheFixturesShape() async throws {
        let rig = ActRig()
        let fixture = try ApprovalCardFixtures.object("client-device-act-send-text-only.json")

        for images in [nil, [PreparedImage]()] as [[PreparedImage]?] {
            rig.transport.clearSent()
            let (envelope, frame) = try await sent(rig, text: "Run the tests again, please.", images: images ?? [])

            XCTAssertEqual(envelope.kind, .send)
            XCTAssertEqual(Set(frame.keys), ["type", "host", "tag", "text", "proof"], "no images key")
            XCTAssertEqual(without("proof", in: frame), without("proof", in: fixture))
            XCTAssertFalse(envelope.carriesImageData)
            let proof = try proofFields(frame)
            let bytes = try ActProof.actionBytes(kind: .send, deviceId: rig.credential.deviceId, host: "kobe",
                                                 tag: "cody-1", actionId: proof.id, createdAtMs: proof.at,
                                                 body: ActProof.sendBody(text: "Run the tests again, please."))
            XCTAssertTrue(actVerifies(signature: proof.sig, over: bytes, publicKeyX963: rig.publicKeyX963))
        }
    }

    func testAnEnvelopeThatGivesUpItsPicturesIsTheSameActionWithoutThem() async throws {
        let rig = ActRig()
        let envelope = try rig.client.signSend(host: "kobe", tag: "cody-1", text: "Look", images: try goldenImages(),
                                               signer: rig.ownSigner)
        XCTAssertTrue(envelope.carriesImageData)

        let stripped = envelope.withoutImageData()

        XCTAssertFalse(stripped.carriesImageData)
        XCTAssertEqual(stripped.actionId, envelope.actionId)
        XCTAssertEqual(stripped.createdAtMs, envelope.createdAtMs)
        XCTAssertEqual(stripped.host, envelope.host)
        XCTAssertEqual(stripped.tag, envelope.tag)
        XCTAssertTrue(envelope.carriesImageData, "the original is a value and is unchanged")

        let textOnly = try rig.client.signSend(host: "kobe", tag: "cody-1", text: "Look", signer: rig.ownSigner)
        XCTAssertFalse(textOnly.carriesImageData)
        XCTAssertEqual(textOnly.withoutImageData(), textOnly, "nothing to give up")
    }

    // MARK: - What the host says

    private func hosted(_ data: Data) -> HostedServerMsg { ServerMsg.decodeHosted(from: data) }

    func testTheGateSaysWhatThePicturesMayBe() throws {
        let frame = hosted(try ApprovalCardFixtures.data("server-session-device-gate-images.json"))

        guard case let .sessionDeviceGate(tag, open, _, images) = frame.msg else {
            return XCTFail("decoded as \(frame.msg)")
        }
        XCTAssertEqual(frame.host, "kobe")
        XCTAssertEqual(tag, "cody-1")
        XCTAssertTrue(open)
        XCTAssertEqual(images, ImageLimitsWire(maxImages: 3, maxImageBytes: 1_048_576, maxTotalBytes: 1_572_864,
                                               maxEdgePx: 2048))
    }

    func testAGateWithNoImagesObjectIsAHostThatTakesNoPictures() throws {
        var object = try ApprovalCardFixtures.object("server-session-device-gate-images.json")
        object.removeValue(forKey: "images")

        let frame = hosted(try JSONSerialization.data(withJSONObject: object))

        guard case let .sessionDeviceGate(_, open, _, images) = frame.msg else {
            return XCTFail("the gate must still decode: \(frame.msg)")
        }
        XCTAssertTrue(open)
        XCTAssertNil(images)
    }

    func testAGateConstructedWithoutLimitsHasNone() {
        guard case let .sessionDeviceGate(_, _, _, images) = ServerMsg.sessionDeviceGate(tag: "cody-1", open: true) else {
            return XCTFail("not a gate")
        }
        XCTAssertNil(images)
    }

    func testATurnSaysHowManyPicturesItCarries() throws {
        let frame = hosted(try ApprovalCardFixtures.data("server-turn-image-count.json"))

        guard case let .sessionTurnDelta(tag, delta) = frame.msg, case let .turnStarted(turn) = delta else {
            return XCTFail("decoded as \(frame.msg)")
        }
        XCTAssertEqual(tag, "cody-1")
        XCTAssertEqual(turn.id, "t0")
        XCTAssertEqual(turn.userInput, "Compare these two")
        XCTAssertEqual(turn.imageCount, 2)
    }

    func testATurnThatDoesNotSayCarriesNoPictures() throws {
        let frame = hosted(try actFixtureData("session_turn_delta.turn_started.sent_from.json"))

        guard case let .sessionTurnDelta(_, delta) = frame.msg, case let .turnStarted(turn) = delta else {
            return XCTFail("decoded as \(frame.msg)")
        }
        XCTAssertEqual(turn.imageCount, 0)
        XCTAssertEqual(DaemonTurn(id: "t", userInput: "x", timestamp: nil, blocks: [], isComplete: true).imageCount, 0)
    }

    func testATurnKeepsItsPictureCountWhenItIsSavedAndRead() throws {
        let turn = DaemonTurn(id: "t0", userInput: "Compare", timestamp: nil, blocks: [], isComplete: true,
                              imageCount: 2)

        let again = try JSONDecoder().decode(DaemonTurn.self, from: try JSONEncoder().encode(turn))

        XCTAssertEqual(again.imageCount, 2)
    }

    func testTheThreePictureRefusalsDecodeAndEachHasItsOwnWords() throws {
        let fixture = try ApprovalCardFixtures.object("server-device-act-result-image-refusals.json")
        let table: [(key: String, reason: ActRefusalReason, notSent: NotSentReason, words: String)] = [
            ("too_many_images", .tooManyImages, .tooManyImages, "At most 3 pictures in one message"),
            ("image_too_large", .imageTooLarge, .imageTooLarge, "Too large for kobe: send fewer pictures"),
            ("image_unreadable", .imageUnreadable, .imageUnreadable, "kobe couldn't read a picture"),
        ]
        XCTAssertEqual(Set(fixture.keys), Set(table.map(\.key)))

        for item in table {
            let object = try XCTUnwrap(fixture[item.key] as? [String: Any], item.key)
            let frame = hosted(try JSONSerialization.data(withJSONObject: object))
            guard case let .deviceActResult(wire) = frame.msg else { XCTFail("\(item.key): \(frame.msg)"); continue }

            XCTAssertEqual(wire.state, .refused, item.key)
            XCTAssertEqual(wire.reason, item.reason, item.key)
            XCTAssertEqual(wire.host, "kobe", item.key)
            XCTAssertEqual(NotSentReason(refusal: wire.reason), item.notSent, item.key)
            XCTAssertEqual(ActCopy.text(for: item.notSent, host: "kobe", device: "Ada's iPhone"), item.words, item.key)
        }
    }

    func testThePictureRefusalsAreNotTheCouldNotDeliverSentence() {
        for reason in [NotSentReason.tooManyImages, .imageTooLarge, .imageUnreadable] {
            XCTAssertNotEqual(ActCopy.text(for: reason, host: "kobe", device: "Ada's iPhone"),
                              ActCopy.text(for: .couldNotDeliver, host: "kobe", device: "Ada's iPhone"))
        }
    }
}

// MARK: - The chat store keeps the gate's limits

@MainActor
final class HostedChatStoreImageLimitsTests: XCTestCase {

    private struct Rig {
        let store: HostedChatStore
        let transport: ChatFakeTransport
    }

    private func makeRig(host: String = "kobe", tag: String = "cody-1") -> Rig {
        let transport = ChatFakeTransport()
        let scheduler = ChatTestScheduler()
        let clock = ChatTestClock()
        let store = HostedChatStore(host: host, tag: tag, client: transport, cache: nil, connected: true,
                                    hostPresent: true, now: clock.now,
                                    schedule: { delay, action in scheduler.schedule(delay, action) },
                                    layoutExecutor: .inline)
        return Rig(store: store, transport: transport)
    }

    private func gate(host: String? = "kobe", tag: String = "cody-1",
                      images: ImageLimitsWire?) -> HostedServerMsg {
        HostedServerMsg(host: host, msg: .sessionDeviceGate(tag: tag, open: true, approvals: .open, images: images))
    }

    private func deliver(_ frame: HostedServerMsg, _ rig: Rig) async {
        rig.transport.frames.send(frame)
        await actPump()
    }

    private let limits = ImageLimitsWire(maxImages: 3, maxImageBytes: 1_048_576, maxTotalBytes: 1_572_864, maxEdgePx: 2048)

    func testTheStoreHasNoLimitsUntilAGateSaysSo() {
        XCTAssertNil(makeRig().store.deviceImageLimits)
    }

    func testTheStoreHoldsTheLimitsOfTheGateAndLosesThemWhenALaterGateHasNone() async throws {
        let rig = makeRig()
        rig.store.open()

        await deliver(hosted(try ApprovalCardFixtures.data("server-session-device-gate-images.json")), rig)
        XCTAssertEqual(rig.store.deviceImageLimits, limits)

        await deliver(gate(images: nil), rig)
        XCTAssertNil(rig.store.deviceImageLimits, "the latest gate is the one that counts")

        await deliver(gate(images: limits), rig)
        XCTAssertEqual(rig.store.deviceImageLimits, limits)
    }

    func testAGateOfAnotherHostOrTagOrThePrimaryChangesNothing() async {
        let rig = makeRig()
        rig.store.open()
        let smaller = ImageLimitsWire(maxImages: 1, maxImageBytes: 10, maxTotalBytes: 10, maxEdgePx: 10)

        await deliver(gate(host: "studio", images: smaller), rig)
        await deliver(gate(host: nil, images: smaller), rig)
        await deliver(gate(tag: "cody-2", images: smaller), rig)

        XCTAssertNil(rig.store.deviceImageLimits)
    }

    private func hosted(_ data: Data) -> HostedServerMsg { ServerMsg.decodeHosted(from: data) }
}
