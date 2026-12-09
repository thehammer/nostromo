// NostromoKit — HostedChatActionsImagesTests.swift
//
// Pictures in the message box of one hosted focus: when they may be attached, what the tray holds,
// and what a send with pictures does. The stack is the one `HostedChatActionsTests` uses (a software
// key, a fake authenticator, a fake transport that logs every frame, clocks the test moves by hand);
// the primary here reports `device_act_images_v1` and the focus's gate says what it takes. What these
// guard:
//   * attach: offered only while sending is, the primary lists `device_act_images_v1` and the focus's
//     latest gate has an `images` object (the reason, in that order, is what the composer says); a
//     fourth picture and a set over the total are refused and not kept; removing a picture works;
//   * send: nothing typed plus pictures is the text "(image attached)"; typed text keeps every text
//     rule (a slash command or too long is still refused, pictures or not); the signed kind is
//     send_images and the frame carries each picture's bytes; a send of text alone stays kind send
//     with no `images` key, and needs none of the picture support; pictures are never sent to a
//     primary or host that stopped taking them, and nothing is prompted or sent then;
//   * Retry within 110 s re-sends the identical bytes;
//   * Not sent: the pictures go back to an empty tray (never over pictures chosen since, and never
//     for a message that may have reached the host);
//   * memory: a message that was delivered or taken back no longer holds picture bytes; one that
//     finished or was dismissed is gone; one that can still be retried keeps them;
//   * the draft store never sees a picture, however it is used;
//   * the words of each picture refusal on a message's status line.

import XCTest
import CryptoKit
@testable import NostromoKit

@MainActor
final class HostedChatActionsImagesTests: XCTestCase {

    private static let gate = ImageLimitsWire(maxImages: 3, maxImageBytes: 1_048_576, maxTotalBytes: 1_572_864,
                                              maxEdgePx: 2048)
    private static let capable: Set<String> = ["act", "device_act_images_v1"]

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
    }

    /// An Act device at tier Act accepted by studio (nil: no state frame yet, so Watch), whose primary
    /// lists `features` and whose focus's gate says `gate` (nil: a gate with no `images`).
    private func makeSetup(features: Set<String> = HostedChatActionsImagesTests.capable,
                           gate: ImageLimitsWire? = HostedChatActionsImagesTests.gate,
                           hostsAccepted: [String]? = ["studio"],
                           drafts: ActDraftStore? = nil) async -> Setup {
        let rig = ActRig(features: features)
        if let hostsAccepted { rig.putAtAct(hostsAccepted: hostsAccepted) }
        let actions = await rig.makeActions(drafts: drafts)
        actions.update(imageLimits: gate)
        return Setup(rig: rig, actions: actions)
    }

    private func pic(_ fill: UInt8, bytes: Int = 2_000, source: ImageSource = .photo) -> PreparedImage {
        ImageFixtures.prepared(bytes: bytes, fill: fill, source: source)
    }

    /// Attaches `pictures`, taps Send with `text`, waits for the message and returns its id.
    @discardableResult
    private func sendPictures(_ s: Setup, text: String = "", _ pictures: [PreparedImage]) async throws -> String {
        for picture in pictures { XCTAssertEqual(s.actions.attach(picture), .attached) }
        let before = s.actions.messages.count
        XCTAssertEqual(s.actions.send(text: text), .started)
        await actEventually("the message appears") { s.actions.messages.count == before + 1 }
        return try XCTUnwrap(s.actions.messages.last?.id)
    }

    private func message(_ s: Setup, _ id: String) throws -> OutgoingMessage {
        try XCTUnwrap(s.actions.messages.first { $0.id == id }, "no message \(id)")
    }

    private func feed(_ s: Setup, _ id: String, _ state: ActResultState, reason: ActRefusalReason? = nil) {
        s.actions.handle(actResultFrame(id, state, reason: reason))
    }

    private func sendFrames(_ s: Setup) -> [[String: Any]] { s.rig.transport.sends("device_act_send") }

    private func proofFields(_ frame: [String: Any]) throws -> (id: String, at: UInt64, sig: String) {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return (try XCTUnwrap(proof["action_id"] as? String),
                try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value),
                try XCTUnwrap(proof["sig"] as? String))
    }

    /// Whether the frame's signature is over `kind` and `body` under the device's key.
    private func verifies(_ s: Setup, _ frame: [String: Any], kind: ActKind, body: Data) throws -> Bool {
        let proof = try proofFields(frame)
        let bytes = try ActProof.actionBytes(kind: kind, deviceId: s.rig.credential.deviceId, host: "studio",
                                             tag: "cody-1", actionId: proof.id, createdAtMs: proof.at, body: body)
        return actVerifies(signature: proof.sig, over: bytes, publicKeyX963: s.rig.publicKeyX963)
    }

    // MARK: - Whether a picture may be attached

    func testAttachingIsOfferedWhenSendingIsAndThePrimaryAndTheHostTakePictures() async {
        let s = await makeSetup()

        XCTAssertEqual(s.actions.canSend, .ok)
        XCTAssertEqual(s.actions.attachAvailability, .ok)
    }

    func testAPrimaryThatDoesNotListPicturesIsTooOld() async {
        let s = await makeSetup(features: ["act"])

        XCTAssertEqual(s.actions.attachAvailability, .primaryTooOld)
    }

    func testAHostWhoseGateHasNoImagesIsTooOldAndWhenItWithdrawsThemToo() async {
        let s = await makeSetup(gate: nil)
        XCTAssertEqual(s.actions.attachAvailability, .hostTooOld)

        s.actions.update(imageLimits: Self.gate)
        XCTAssertEqual(s.actions.attachAvailability, .ok)

        s.actions.update(imageLimits: nil)
        XCTAssertEqual(s.actions.attachAvailability, .hostTooOld, "the latest gate is the one that counts")
    }

    func testThePrimaryIsSaidToBeTooOldBeforeTheHost() async {
        let s = await makeSetup(features: ["act"], gate: nil)

        XCTAssertEqual(s.actions.attachAvailability, .primaryTooOld)
    }

    func testWhenSendingIsNotAvailableThatIsWhyAttachingIsNot() async {
        let watch = await makeSetup(hostsAccepted: nil)
        XCTAssertEqual(watch.actions.canSend, .watch)
        XCTAssertEqual(watch.actions.attachAvailability, .sendUnavailable(.watch))

        let notAccepted = await makeSetup(hostsAccepted: ["kobe"])
        XCTAssertEqual(notAccepted.actions.attachAvailability, .sendUnavailable(.notAccepted(host: "studio")))

        let closed = await makeSetup()
        closed.actions.update(chatCurrent: true, gateOpen: false)
        XCTAssertEqual(closed.actions.attachAvailability, .sendUnavailable(.focusClosed))

        let notCurrent = await makeSetup()
        notCurrent.actions.update(chatCurrent: false, gateOpen: true)
        XCTAssertEqual(notCurrent.actions.attachAvailability, .sendUnavailable(.notCurrent))
    }

    func testAPrimaryThatDoesNotServeActAtAllIsASendProblemNotAPictureOne() async {
        let s = await makeSetup(features: [])

        XCTAssertEqual(s.actions.attachAvailability, .sendUnavailable(.noAct))
    }

    // MARK: - The tray

    func testAttachingAPictureHoldsItInTheTrayInOrder() async {
        let s = await makeSetup()
        XCTAssertTrue(s.actions.imageTray.isEmpty)

        XCTAssertEqual(s.actions.attach(pic(1, source: .appScreen)), .attached)
        XCTAssertEqual(s.actions.attach(pic(2, source: .pasted)), .attached)

        XCTAssertEqual(s.actions.imageTray.images.map(\.source), [.appScreen, .pasted])
        XCTAssertEqual(s.actions.imageTray.images.map(\.data), [pic(1).data, pic(2).data])
    }

    func testAttachingWhileItIsNotOfferedSaysWhyAndHoldsNothing() async {
        let old = await makeSetup(features: ["act"])
        XCTAssertEqual(old.actions.attach(pic(1)), .unavailable(.primaryTooOld))
        XCTAssertTrue(old.actions.imageTray.isEmpty)

        let oldHost = await makeSetup(gate: nil)
        XCTAssertEqual(oldHost.actions.attach(pic(1)), .unavailable(.hostTooOld))
        XCTAssertTrue(oldHost.actions.imageTray.isEmpty)

        let watch = await makeSetup(hostsAccepted: nil)
        XCTAssertEqual(watch.actions.attach(pic(1)), .unavailable(.sendUnavailable(.watch)))
        XCTAssertTrue(watch.actions.imageTray.isEmpty)
    }

    func testAFourthPictureIsRefusedAndNotKept() async {
        let s = await makeSetup()
        for fill in 1...3 { XCTAssertEqual(s.actions.attach(pic(UInt8(fill))), .attached) }

        XCTAssertEqual(s.actions.attach(pic(4)), .refused(.tooMany))

        XCTAssertEqual(s.actions.imageTray.images.count, 3)
    }

    func testAPictureThatTakesTheSetOverTheTotalIsRefusedAndNotKept() async {
        let s = await makeSetup()
        XCTAssertEqual(s.actions.attach(pic(1, bytes: 1_000_000)), .attached)

        XCTAssertEqual(s.actions.attach(pic(2, bytes: 600_000)), .refused(.tooLargeTogether))

        XCTAssertEqual(s.actions.imageTray.images.map(\.byteCount), [1_000_000])
    }

    func testRemovingAPictureTakesThatOneOut() async {
        let s = await makeSetup()
        for fill in 1...3 { s.actions.attach(pic(UInt8(fill))) }

        s.actions.removeImage(at: 1)

        XCTAssertEqual(s.actions.imageTray.images.map(\.data), [pic(1).data, pic(3).data])
        XCTAssertEqual(s.actions.attach(pic(4)), .attached, "there is room again")
    }

    func testTheLimitsAreTheHostsWhenItTakesLessAndTheKitsWhenItSaysNothing() async {
        let tighter = ImageLimitsWire(maxImages: 2, maxImageBytes: 500_000, maxTotalBytes: 800_000, maxEdgePx: 1024)
        let s = await makeSetup(gate: tighter)
        XCTAssertEqual(s.actions.imageLimits, DeviceImageLimits(gate: tighter))
        XCTAssertEqual(s.actions.attach(pic(1)), .attached)
        XCTAssertEqual(s.actions.attach(pic(2)), .attached)
        XCTAssertEqual(s.actions.attach(pic(3)), .refused(.tooMany), "the host takes two")

        s.actions.update(imageLimits: nil)
        XCTAssertEqual(s.actions.imageLimits, DeviceImageLimits())
    }

    // MARK: - Send

    func testAnEmptyBoxWithOnePictureSendsTheImageOnlyTextWithItsPictureSigned() async throws {
        let s = await makeSetup()
        let picture = pic(7, bytes: 3_000, source: .appScreen)

        let id = try await sendPictures(s, [picture])

        XCTAssertEqual(s.rig.authenticator.callCount, 1)
        XCTAssertEqual(s.rig.transport.sentTypes, ["device_act_send"], "exactly one frame")
        let sent = try message(s, id)
        XCTAssertEqual(sent.text, "(image attached)")
        XCTAssertEqual(sent.text, ActCopy.imageOnlyText)
        XCTAssertEqual(sent.envelope.kind, .sendImages)
        XCTAssertEqual(sent.images.map(\.byteCount), [3_000])
        XCTAssertEqual(sent.images.map(\.source), [.appScreen])

        let frame = try XCTUnwrap(sendFrames(s).first)
        XCTAssertEqual(frame["text"] as? String, "(image attached)")
        XCTAssertEqual(frame["host"] as? String, "studio")
        XCTAssertEqual(frame["tag"] as? String, "cody-1")
        let wire = try XCTUnwrap(frame["images"] as? [[String: Any]])
        XCTAssertEqual(wire.count, 1)
        XCTAssertEqual(wire[0]["data"] as? String, picture.data.base64EncodedString())
        XCTAssertEqual(wire[0]["media_type"] as? String, "image/jpeg")
        XCTAssertEqual(wire[0]["source"] as? String, "app_screen")
        XCTAssertTrue(try verifies(s, frame, kind: .sendImages,
                                   body: ActProof.sendImagesBody(text: "(image attached)", images: [picture])))
        XCTAssertFalse(try verifies(s, frame, kind: .send, body: ActProof.sendBody(text: "(image attached)")),
                       "it is not signed as a text-only send")
        XCTAssertTrue(s.actions.imageTray.isEmpty, "the tray is emptied once the message exists")
    }

    func testABlankBoxWithPicturesSendsTheImageOnlyText() async throws {
        for blank in ["", "   ", "\n \n\t"] {
            let s = await makeSetup()

            let id = try await sendPictures(s, text: blank, [pic(1), pic(2)])

            XCTAssertEqual(try message(s, id).text, "(image attached)", "\"\(blank)\"")
            let frame = try XCTUnwrap(sendFrames(s).first)
            XCTAssertEqual(frame["text"] as? String, "(image attached)")
            XCTAssertEqual((frame["images"] as? [Any])?.count, 2)
        }
    }

    func testTypedTextIsSentAsTypedWithItsPicturesAndTheDraftItCameFromIsCleared() async throws {
        let s = await makeSetup()
        let caption = "What is wrong with this card?"
        s.actions.draft = caption
        let pictures = [pic(1, source: .photo), pic(2, source: .pasted), pic(3, source: .appScreen)]

        let id = try await sendPictures(s, text: caption, pictures)

        let sent = try message(s, id)
        XCTAssertEqual(sent.text, caption)
        XCTAssertEqual(sent.envelope.kind, .sendImages)
        XCTAssertEqual(sent.images.count, 3)
        let frame = try XCTUnwrap(sendFrames(s).first)
        XCTAssertEqual(frame["text"] as? String, caption)
        XCTAssertEqual((frame["images"] as? [[String: Any]])?.map { $0["source"] as? String },
                       ["photo", "pasted", "app_screen"], "in the order they were chosen")
        XCTAssertTrue(try verifies(s, frame, kind: .sendImages,
                                   body: ActProof.sendImagesBody(text: caption, images: pictures)))
        XCTAssertEqual(s.actions.draft, "")
        XCTAssertTrue(s.actions.imageTray.isEmpty)
    }

    func testTextThatCannotBeSentCannotBeSentWithPicturesEither() async {
        let tooLong = String(repeating: "a", count: HostedChatActions.maxScalars + 1)
        for (text, why) in [("/clear", NotSentReason.slashCommand), ("  /compact now", .slashCommand), (tooLong, .tooLong)] {
            let s = await makeSetup()
            s.actions.attach(pic(1))

            XCTAssertEqual(s.actions.send(text: text), .invalid(why), "\(why)")

            await actSettle()
            XCTAssertEqual(s.rig.authenticator.callCount, 0, "no prompt")
            XCTAssertTrue(s.rig.transport.sent.isEmpty, "nothing on the wire")
            XCTAssertTrue(s.actions.messages.isEmpty)
            XCTAssertEqual(s.actions.imageTray.images.count, 1, "the picture waits for a text that can go")
        }
    }

    func testNothingTypedAndNoPicturesIsStillNothingToSend() async {
        let s = await makeSetup()

        XCTAssertEqual(s.actions.send(text: "  "), .invalid(.empty))
        XCTAssertEqual(s.rig.authenticator.callCount, 0)
    }

    func testASendOfTextAloneIsStillKindSendWithNoPicturesKeyEvenWhereTheyAreTaken() async throws {
        let s = await makeSetup()
        let text = "Run the tests again, please."

        XCTAssertEqual(s.actions.send(text: text), .started)
        await actEventually("the message appears") { !s.actions.messages.isEmpty }

        let id = try XCTUnwrap(s.actions.messages.first?.id)
        XCTAssertEqual(try message(s, id).envelope.kind, .send)
        XCTAssertTrue(try message(s, id).images.isEmpty)
        let frame = try XCTUnwrap(sendFrames(s).first)
        XCTAssertNil(frame["images"], "the key is not there at all")
        XCTAssertTrue(try verifies(s, frame, kind: .send, body: ActProof.sendBody(text: text)))
    }

    func testASendOfTextAloneNeedsNoPictureSupportFromThePrimaryOrTheHost() async throws {
        let s = await makeSetup(features: ["act"], gate: nil)

        XCTAssertEqual(s.actions.send(text: "hello"), .started)
        await actEventually("the message appears") { !s.actions.messages.isEmpty }

        XCTAssertEqual(try XCTUnwrap(s.actions.messages.first).envelope.kind, .send)
        XCTAssertEqual(sendFrames(s).count, 1)
    }

    func testPicturesAreNotSentWhenThePrimaryStoppedListingThemAndNothingIsPromptedOrSent() async {
        let s = await makeSetup()
        s.actions.attach(pic(1))
        s.rig.transport.features = ["act"]

        XCTAssertEqual(s.actions.send(text: "look"), .imagesUnavailable(.primaryTooOld))

        await actSettle()
        XCTAssertEqual(s.rig.authenticator.callCount, 0)
        XCTAssertTrue(s.rig.transport.sent.isEmpty)
        XCTAssertTrue(s.actions.messages.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 1, "the picture is still there")
    }

    func testPicturesAreNotSentWhenTheHostStoppedTakingThemAndNothingIsPromptedOrSent() async {
        let s = await makeSetup()
        s.actions.attach(pic(1))
        s.actions.update(imageLimits: nil)

        XCTAssertEqual(s.actions.send(text: ""), .imagesUnavailable(.hostTooOld))

        await actSettle()
        XCTAssertEqual(s.rig.authenticator.callCount, 0)
        XCTAssertTrue(s.rig.transport.sent.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 1)
    }

    func testPicturesAreNotSentWhileSendingItselfIsNotAvailable() async {
        let s = await makeSetup()
        s.actions.attach(pic(1))
        s.actions.update(chatCurrent: false, gateOpen: true)

        XCTAssertEqual(s.actions.send(text: ""), .unavailable(.notCurrent))

        await actSettle()
        XCTAssertEqual(s.rig.authenticator.callCount, 0)
        XCTAssertTrue(s.rig.transport.sent.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 1)
    }

    func testASendWhoseAuthenticationFailsCreatesNoMessageAndKeepsThePictures() async {
        let s = await makeSetup()
        s.rig.authenticator.mode = .fail
        s.actions.attach(pic(1))

        XCTAssertEqual(s.actions.send(text: "look"), .started)
        await actEventually("the prompt was answered") { s.rig.authenticator.callCount == 1 }
        await actSettle()

        XCTAssertTrue(s.actions.messages.isEmpty)
        XCTAssertTrue(s.rig.transport.sent.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 1, "nothing was sent, so nothing was taken out")
    }

    // MARK: - Retry

    func testRetryWithinOneHundredAndTenSecondsSendsTheIdenticalEnvelopeWithItsPictures() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1), pic(2)])
        let original = try message(s, id).envelope
        feed(s, id, .refused, reason: .rateLimited)
        s.rig.time.advance(seconds: 60)

        s.actions.retry(id: id)

        await actEventually("the envelope goes again") { self.sendFrames(s).count == 2 }
        let frames = s.rig.transport.sendData("device_act_send")
        XCTAssertEqual(frames[0], frames[1], "the same action id, stamp, signature, text and picture bytes")
        XCTAssertEqual(try message(s, id).envelope, original)
        XCTAssertEqual(try message(s, id).state, .sending)
        XCTAssertEqual(s.actions.messages.count, 1)
    }

    func testARetryThatGoesTakesThePicturesItPutBackOutOfTheTrayAgain() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        feed(s, id, .refused, reason: .rateLimited)
        XCTAssertEqual(s.actions.imageTray.images.count, 1, "the premise: they came back")

        s.actions.retry(id: id)

        await actEventually("the envelope goes again") { self.sendFrames(s).count == 2 }
        XCTAssertTrue(s.actions.imageTray.isEmpty, "they are on their way, not waiting to be sent a second time")
    }

    // MARK: - Not sent: the pictures come back

    func testANotSentMessagePutsItsPicturesBackInAnEmptyTray() async throws {
        let s = await makeSetup()
        let pictures = [pic(1, source: .appScreen), pic(2, source: .pasted)]
        let id = try await sendPictures(s, text: "look", pictures)
        XCTAssertTrue(s.actions.imageTray.isEmpty)

        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertEqual(s.actions.imageTray.images.map(\.data), pictures.map(\.data))
        XCTAssertEqual(s.actions.imageTray.images.map(\.sha256), pictures.map(\.sha256))
        XCTAssertEqual(s.actions.imageTray.images.map(\.source), [.appScreen, .pasted])
    }

    func testEveryKindOfNotSentPutsThePicturesBackExceptMayHaveReached() async throws {
        let cases: [(ActResultState, ActRefusalReason?)] = [
            (.refused, .rateLimited), (.refused, .hostUnreachable), (.refused, .expired),
            (.refused, .tooManyImages), (.refused, .imageTooLarge), (.refused, .imageUnreadable),
            (.refused, .sessionEnded), (.lost, nil),
        ]
        for (state, reason) in cases {
            let s = await makeSetup()
            let id = try await sendPictures(s, text: "look", [pic(1)])

            feed(s, id, state, reason: reason)

            XCTAssertEqual(s.actions.imageTray.images.count, 1, "\(state) \(String(describing: reason))")
        }
    }

    func testASendThatNeverWentOutBecauseTheLinkDroppedPutsThePicturesBack() async throws {
        let s = await makeSetup()
        s.rig.authenticator.mode = .suspend
        s.actions.attach(pic(1))
        XCTAssertEqual(s.actions.send(text: "look"), .started)
        await actEventually("the prompt is up") { s.rig.authenticator.pendingCount == 1 }
        await s.rig.setConnected(false)

        s.rig.authenticator.resumePending(with: SpyContext())

        await actEventually("the message appears") { !s.actions.messages.isEmpty }
        let id = try XCTUnwrap(s.actions.messages.first?.id)
        XCTAssertEqual(try message(s, id).state, .notSent(.noConnection))
        XCTAssertTrue(s.rig.transport.sent.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 1)
    }

    func testANotSentMessageDoesNotMixItsPicturesIntoPicturesChosenSince() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        XCTAssertEqual(s.actions.attach(pic(9)), .attached, "the operator is already on the next message")

        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertEqual(s.actions.imageTray.images.map(\.data), [pic(9).data], "only what they chose since")
    }

    func testAMessageThatMayHaveReachedTheHostDoesNotPutItsPicturesBack() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])

        feed(s, id, .lost, reason: .mayHaveReached)

        XCTAssertEqual(try message(s, id).state, .notSent(.mayHaveReached))
        XCTAssertTrue(s.actions.imageTray.isEmpty, "sending them from the tray would be a second message")
    }

    func testADeliveredMessageDoesNotPutItsPicturesBack() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])

        feed(s, id, .queued)
        feed(s, id, .delivered)

        XCTAssertTrue(s.actions.imageTray.isEmpty)
    }

    // MARK: - Memory: picture bytes are held only while a retry can use them

    func testAMessageHoldsItsPictureBytesWhileItIsSendingAndAfterItWasNotSent() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        XCTAssertTrue(try message(s, id).envelope.carriesImageData, "sending")

        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertTrue(try message(s, id).envelope.carriesImageData, "a Retry needs the same bytes")
    }

    func testAMessageThatMayHaveReachedKeepsItsBytesForTheRetryOfTheSameEnvelope() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])

        feed(s, id, .lost, reason: .mayHaveReached)

        XCTAssertTrue(try message(s, id).envelope.carriesImageData)
    }

    func testADeliveredMessageDropsItsPictureBytesAndStaysTheSameMessage() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1), pic(2)])
        let before = try message(s, id)

        feed(s, id, .delivered)

        let after = try message(s, id)
        XCTAssertEqual(after.state, .delivered)
        XCTAssertFalse(after.envelope.carriesImageData)
        XCTAssertEqual(after.envelope.actionId, before.envelope.actionId)
        XCTAssertEqual(after.images.count, 2, "what the row draws (thumbnails) stays")
    }

    func testATakenBackMessageDropsItsPictureBytes() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])

        feed(s, id, .takenBack)

        XCTAssertEqual(try message(s, id).state, .takenBack)
        XCTAssertFalse(try message(s, id).envelope.carriesImageData)
    }

    func testAMessageThatIsDeliveredAfterBeingQueuedDropsItsPictureBytes() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])

        feed(s, id, .queued)
        feed(s, id, .delivered)

        XCTAssertFalse(try message(s, id).envelope.carriesImageData)
    }

    func testAMessageThatFinishedBecauseItsTurnAppearedIsGone() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, [pic(1)])
        feed(s, id, .delivered)
        XCTAssertEqual(s.actions.messages.map(\.id), [id], "the premise: delivered, turn not seen yet")

        let turn = DaemonTurn(id: "t1", userInput: "(image attached)", timestamp: nil, blocks: [], isComplete: false,
                              sentFrom: SentFrom(deviceName: "Ada's iPhone", deviceKind: .iphone), imageCount: 1)
        s.actions.reconcile(turns: [turn])

        XCTAssertTrue(s.actions.messages.isEmpty)
    }

    func testADismissedMessageIsGone() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        feed(s, id, .refused, reason: .rateLimited)

        s.actions.discard(id: id)

        XCTAssertTrue(s.actions.messages.isEmpty)
    }

    // MARK: - The words of a refusal

    func testEachPictureRefusalIsSaidInItsOwnWordsOnTheMessage() async throws {
        let table: [(ActRefusalReason, String)] = [
            (.tooManyImages, "At most 3 pictures in one message"),
            (.imageTooLarge, "Too large for studio: send fewer pictures"),
            (.imageUnreadable, "studio couldn't read a picture"),
        ]
        for (reason, words) in table {
            let s = await makeSetup()
            let id = try await sendPictures(s, text: "look", [pic(1)])

            feed(s, id, .refused, reason: reason)

            XCTAssertEqual(try message(s, id).state, .notSent(NotSentReason(refusal: reason)))
            XCTAssertEqual(s.actions.statusText(for: try message(s, id)), words)
        }
    }

    // MARK: - The draft store never sees a picture

    private func draftStore(_ s: ActRig, in directory: URL) -> (ActDraftStore, URL) {
        let url = directory.appendingPathComponent("act-drafts.json")
        return (ActDraftStore(url: url, now: { [time = s.time] in time.date }), url)
    }

    func testThePictureBytesNeverReachTheDraftStoreWhateverHappensToTheMessage() async throws {
        let directory = try actTemporaryDirectory(for: self)
        let rig = ActRig(features: Self.capable)
        rig.putAtAct()
        let (drafts, url) = draftStore(rig, in: directory)
        let actions = await rig.makeActions(drafts: drafts)
        actions.update(imageLimits: Self.gate)
        let s = Setup(rig: rig, actions: actions)

        let marker = "IMAGE-BYTES-MARKER-7c1e"
        let data = Data(marker.utf8) + Data(repeating: 0x41, count: 300)
        let picture = PreparedImage(data: data, mediaType: "image/jpeg", source: .photo, pixelWidth: 10,
                                    pixelHeight: 10, thumbnail: ImageFixtures.pixelImage())
        let encoded = String(data.base64EncodedString().prefix(24))

        func storedBytes() -> Data {
            drafts.flush()
            return (try? Data(contentsOf: url)) ?? Data()
        }
        func assertNoPicture(_ when: String, file: StaticString = #filePath, line: UInt = #line) {
            let bytes = storedBytes()
            XCTAssertNil(bytes.range(of: Data(marker.utf8)), "raw bytes after \(when)", file: file, line: line)
            XCTAssertNil(bytes.range(of: Data(encoded.utf8)), "base64 after \(when)", file: file, line: line)
        }

        actions.draft = "caption for the picture"
        XCTAssertEqual(actions.attach(picture), .attached)
        assertNoPicture("attaching")
        XCTAssertNotNil(String(data: storedBytes(), encoding: .utf8)?.range(of: "caption for the picture"),
                        "the premise: the draft text is kept")

        let id = try await sendPictures(s, text: "caption for the picture", [])
        assertNoPicture("sending")

        feed(s, id, .refused, reason: .rateLimited)
        XCTAssertEqual(actions.imageTray.images.count, 1, "the premise: the picture is back in the tray")
        XCTAssertEqual(drafts.load(host: "studio", tag: "cody-1"), "caption for the picture")
        assertNoPicture("a Not sent message put its text and picture back")
    }

    func testAnImageOnlySendLeavesNothingOfThePictureInTheDraftStore() async throws {
        let directory = try actTemporaryDirectory(for: self)
        let rig = ActRig(features: Self.capable)
        rig.putAtAct()
        let (drafts, url) = draftStore(rig, in: directory)
        let actions = await rig.makeActions(drafts: drafts)
        actions.update(imageLimits: Self.gate)
        let s = Setup(rig: rig, actions: actions)
        let data = Data("IMAGE-ONLY-MARKER-93ab".utf8) + Data(repeating: 0x42, count: 200)
        let picture = PreparedImage(data: data, mediaType: "image/jpeg", source: .pasted, pixelWidth: 10,
                                    pixelHeight: 10, thumbnail: ImageFixtures.pixelImage())

        let id = try await sendPictures(s, [picture])
        feed(s, id, .refused, reason: .imageUnreadable)

        drafts.flush()
        let bytes = (try? Data(contentsOf: url)) ?? Data()
        XCTAssertNil(bytes.range(of: Data("IMAGE-ONLY-MARKER-93ab".utf8)))
        XCTAssertNil(bytes.range(of: Data(String(data.base64EncodedString().prefix(24)).utf8)))
    }
}
