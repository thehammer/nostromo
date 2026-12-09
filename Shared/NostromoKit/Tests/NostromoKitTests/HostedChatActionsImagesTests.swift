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
//   * the words of each picture refusal on a message's status line;
//   * Retry and the daemon's picture resend cap (the first send plus 2 resends, then "can't be
//     retried"); a message that may have reached the host stays so whatever a resend does;
//   * a picture attached while a send is in flight stays for the next message; sent pictures leave the
//     tray by identity, not by their bytes;
//   * a pictures-only message that is Not sent puts nothing in the box;
//   * pictures that wait for a Mac that no longer takes them, or takes fewer or smaller ones, block
//     Send (the tray is kept so they can be removed) and say why;
//   * picture bytes are dropped once 110 s pass, once a refusal is final, once the resends are spent
//     and on memory pressure; the thumbnails a row draws stay.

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

    // MARK: - Helpers for the sections below

    /// Taps Retry and waits until `count` send frames have gone.
    private func retryAndWait(_ s: Setup, _ id: String, frames count: Int) async {
        s.actions.retry(id: id)
        await actEventually("the envelope has gone \(count) times") { self.sendFrames(s).count == count }
    }

    private func canRetry(_ s: Setup, _ id: String) throws -> Bool { s.actions.canRetry(try message(s, id)) }

    // MARK: - Retry and the daemon's picture resend cap

    func testThePictureResendCapIsTwo() {
        XCTAssertEqual(OutgoingMessage.maxPictureResends, 2)
    }

    func testEveryEnvelopeThatWentOnTheSocketIsCountedAndOneThatDidNotIsNot() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        XCTAssertEqual(try message(s, id).wireSends, 1)

        feed(s, id, .refused, reason: .rateLimited)
        await retryAndWait(s, id, frames: 2)
        XCTAssertEqual(try message(s, id).wireSends, 2)

        feed(s, id, .refused, reason: .rateLimited)
        s.rig.session.lock()
        s.rig.authenticator.mode = .suspend
        s.actions.retry(id: id)
        await actEventually("the prompt is up") { s.rig.authenticator.pendingCount == 1 }
        await s.rig.setConnected(false)
        s.rig.authenticator.resumePending(with: SpyContext())
        await actSettle()

        XCTAssertEqual(try message(s, id).wireSends, 2, "a transmit the client refused does not count")
        XCTAssertEqual(sendFrames(s).count, 2)
    }

    func testAPictureMessageIsRetriedAtMostTwiceAndThenRetryIsNotOfferedAndNoFourthFrameGoes() async throws {
        let failures: [(ActResultState, ActRefusalReason?)] = [(.lost, nil), (.refused, .rateLimited)]
        for (state, reason) in failures {
            let s = await makeSetup()
            let id = try await sendPictures(s, text: "look", [pic(1)])
            XCTAssertFalse(try message(s, id).resendsSpent)

            feed(s, id, state, reason: reason)
            XCTAssertTrue(try canRetry(s, id), "the first send failed: both resends are left")
            await retryAndWait(s, id, frames: 2)
            feed(s, id, state, reason: reason)
            XCTAssertFalse(try message(s, id).resendsSpent)
            XCTAssertTrue(try canRetry(s, id), "one resend left")
            await retryAndWait(s, id, frames: 3)
            XCTAssertFalse(try message(s, id).envelope.carriesImageData,
                           "the last allowed send has gone: the envelope can never go again, so it holds no bytes")
            feed(s, id, state, reason: reason)

            let spent = try message(s, id)
            XCTAssertTrue(spent.resendsSpent, "\(state)")
            XCTAssertFalse(s.actions.canRetry(spent), "\(state)")
            s.actions.retry(id: id)
            await actSettle()
            XCTAssertEqual(sendFrames(s).count, 3, "no fourth frame, however often Retry is tapped (\(state))")
            s.actions.retry(id: id)
            await actSettle()
            XCTAssertEqual(sendFrames(s).count, 3)
            XCTAssertEqual(s.actions.statusText(for: try message(s, id)), ActCopy.notSentNoRetry)
            XCTAssertEqual(ActCopy.notSentNoRetry, "Not sent, and it can't be retried")
            let controls = OutgoingRow.controls(for: try message(s, id), canRetry: try canRetry(s, id))
            XCTAssertFalse(controls.showsRetry)
            XCTAssertTrue(controls.showsCopy, "the text can still be copied")
        }
    }

    func testAPictureMessageThatMayHaveReachedIsSaidSoNotCantBeRetriedOnceTheResendsAreSpent() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])

        for frames in 1...3 {
            feed(s, id, .lost, reason: .mayHaveReached)
            if frames < 3 {
                XCTAssertTrue(try canRetry(s, id), "send \(frames) of 3 failed")
                await retryAndWait(s, id, frames: frames + 1)
            }
        }

        XCTAssertTrue(try message(s, id).resendsSpent)
        XCTAssertFalse(try canRetry(s, id))
        s.actions.retry(id: id)
        await actSettle()
        XCTAssertEqual(sendFrames(s).count, 3)
        XCTAssertEqual(s.actions.statusText(for: try message(s, id)), ActCopy.mayHaveReached("studio"))
        XCTAssertEqual(try message(s, id).state, .notSent(.mayHaveReached))
        let controls = OutgoingRow.controls(for: try message(s, id), canRetry: false)
        XCTAssertTrue(controls.showsCopy)
        XCTAssertTrue(controls.dismissNeedsConfirmation)
        XCTAssertTrue(s.actions.imageTray.isEmpty)
        XCTAssertEqual(s.actions.draft, "")
    }

    func testATextMessageHasNoResendCountAndKeepsOfferingRetry() async throws {
        let s = await makeSetup()
        XCTAssertEqual(s.actions.send(text: "hello"), .started)
        await actEventually("the message appears") { !s.actions.messages.isEmpty }
        let id = try XCTUnwrap(s.actions.messages.first?.id)

        for frames in 1...5 {
            feed(s, id, .refused, reason: .rateLimited)
            XCTAssertFalse(try message(s, id).resendsSpent, "after send \(frames)")
            XCTAssertTrue(try canRetry(s, id), "after send \(frames)")
            await retryAndWait(s, id, frames: frames + 1)
        }
    }

    func testAPictureMessageWithinItsResendsKeepsOfferingRetryAndSaysItsOwnReason() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertTrue(try canRetry(s, id))
        XCTAssertEqual(s.actions.statusText(for: try message(s, id)),
                       ActCopy.text(for: .rateLimited, host: "studio", device: "Ada's iPhone"))
    }

    // MARK: - A message that may have reached the host stays so

    private enum LaterFailure: CaseIterable, CustomStringConvertible {
        case rateLimited, hostUnreachable, expired, imageTooLarge, sessionEnded, lost, neverReceived, localRefusal
        var description: String { "\(self)" }
    }

    /// Sends (`pictures` or text), has the host say it may have reached, retries, then makes the resend
    /// fail the way `failure` says. Returns the id.
    private func mayHaveReachedThenResendFails(_ s: Setup, pictures: Bool, _ failure: LaterFailure) async throws -> String {
        let id: String
        if pictures {
            id = try await sendPictures(s, text: "look", [pic(1)])
        } else {
            XCTAssertEqual(s.actions.send(text: "look"), .started)
            await actEventually("the message appears") { !s.actions.messages.isEmpty }
            id = try XCTUnwrap(s.actions.messages.first?.id)
        }
        feed(s, id, .lost, reason: .mayHaveReached)
        XCTAssertEqual(try message(s, id).state, .notSent(.mayHaveReached))
        XCTAssertTrue(try canRetry(s, id), "the premise: within the window the same envelope may go")

        if failure == .localRefusal {
            s.rig.session.lock()
            s.rig.authenticator.mode = .suspend
            s.actions.retry(id: id)
            await actEventually("the prompt is up") { s.rig.authenticator.pendingCount == 1 }
            await s.rig.setConnected(false)
            s.rig.authenticator.resumePending(with: SpyContext())
            await actSettle()
            return id
        }

        await retryAndWait(s, id, frames: 2)
        switch failure {
        case .rateLimited:     feed(s, id, .refused, reason: .rateLimited)
        case .hostUnreachable: feed(s, id, .refused, reason: .hostUnreachable)
        case .expired:         feed(s, id, .refused, reason: .expired)
        case .imageTooLarge:   feed(s, id, .refused, reason: .imageTooLarge)
        case .sessionEnded:    feed(s, id, .refused, reason: .sessionEnded)
        case .lost:            feed(s, id, .lost)
        case .neverReceived:
            await s.rig.setConnected(false)     // what was sent and not answered is now in doubt
            feed(s, id, .neverReceived)
        case .localRefusal:    break
        }
        return id
    }

    func testAPictureMessageThatMayHaveReachedStaysSoWhateverAResendOfItDoesAndNeverReturnsToTheBox() async throws {
        for failure in LaterFailure.allCases {
            let s = await makeSetup()

            let id = try await mayHaveReachedThenResendFails(s, pictures: true, failure)

            XCTAssertEqual(try message(s, id).state, .notSent(.mayHaveReached), "\(failure)")
            XCTAssertEqual(s.actions.draft, "", "its text is not put in the box (\(failure))")
            XCTAssertTrue(s.actions.imageTray.isEmpty, "its pictures are not put in the tray (\(failure))")
            XCTAssertEqual(s.actions.statusText(for: try message(s, id)), ActCopy.mayHaveReached("studio"), "\(failure)")
        }
    }

    func testATextMessageThatMayHaveReachedStaysSoWhateverAResendOfItDoesAndNeverReturnsToTheBox() async throws {
        for failure in LaterFailure.allCases where failure != .imageTooLarge {
            let s = await makeSetup()

            let id = try await mayHaveReachedThenResendFails(s, pictures: false, failure)

            XCTAssertEqual(try message(s, id).state, .notSent(.mayHaveReached), "\(failure)")
            XCTAssertEqual(s.actions.draft, "", "its text is not put in the box (\(failure))")
            XCTAssertTrue(s.actions.imageTray.isEmpty)
        }
    }

    func testAMessageThatMayHaveReachedAndIsThenDeliveredByAResendIsDelivered() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        feed(s, id, .lost, reason: .mayHaveReached)
        await retryAndWait(s, id, frames: 2)

        feed(s, id, .delivered)

        XCTAssertEqual(try message(s, id).state, .delivered)
        XCTAssertEqual(s.actions.draft, "")
        XCTAssertTrue(s.actions.imageTray.isEmpty)
    }

    // MARK: - A picture attached while a send is in flight

    func testAPictureAttachedWhileTheSendWaitsForFaceIDStaysForTheNextMessageAndIsNotInTheSentOne() async throws {
        let s = await makeSetup()
        s.rig.authenticator.mode = .suspend
        let sent = pic(5)
        let later = pic(6)
        XCTAssertEqual(s.actions.attach(sent), .attached)
        XCTAssertEqual(s.actions.send(text: "look"), .started)
        await actEventually("the prompt is up") { s.rig.authenticator.pendingCount == 1 }

        XCTAssertEqual(s.actions.attach(later), .attached, "he is already on the next message")
        s.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the message appears") { s.actions.messages.count == 1 }

        let frame = try XCTUnwrap(sendFrames(s).first)
        let wire = try XCTUnwrap(frame["images"] as? [[String: Any]])
        XCTAssertEqual(wire.count, 1, "only the picture that was in the tray at the tap")
        XCTAssertEqual(wire[0]["data"] as? String, sent.data.base64EncodedString())
        XCTAssertEqual(s.actions.messages[0].images.count, 1)
        XCTAssertEqual(s.actions.imageTray.images.map(\.id), [later.id], "the later one waits for the next message")
    }

    func testSentPicturesLeaveTheTrayByIdentityNotByTheirBytes() async throws {
        let s = await makeSetup()
        s.rig.authenticator.mode = .suspend
        let sent = pic(7)
        let sameBytes = pic(7)
        XCTAssertEqual(sent, sameBytes, "the premise: equal as pictures")
        XCTAssertNotEqual(sent.id, sameBytes.id)
        s.actions.attach(sent)
        XCTAssertEqual(s.actions.send(text: ""), .started)
        await actEventually("the prompt is up") { s.rig.authenticator.pendingCount == 1 }

        s.actions.attach(sameBytes)
        s.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the message appears") { s.actions.messages.count == 1 }

        XCTAssertEqual(s.actions.imageTray.images.map(\.id), [sameBytes.id], "the one that was not sent stays")
    }

    func testARetryTakesOnlyItsOwnPicturesOutOfTheTrayEvenWhenAnotherHasTheSameBytes() async throws {
        let s = await makeSetup()
        let first = pic(8)
        let id = try await sendPictures(s, text: "look", [first])
        feed(s, id, .refused, reason: .rateLimited)
        XCTAssertEqual(s.actions.imageTray.images.map(\.id), [first.id], "the premise: it came back")
        let next = pic(8)
        XCTAssertEqual(s.actions.attach(next), .attached)

        await retryAndWait(s, id, frames: 2)

        XCTAssertEqual(s.actions.imageTray.images.map(\.id), [next.id], "the next message's picture stays")
    }

    // MARK: - A pictures-only message that is Not sent puts nothing in the box

    func testAPicturesOnlyMessageThatIsNotSentPutsNothingInTheBoxAndTheDraftStoreNeverSeesTheImageText() async throws {
        let directory = try actTemporaryDirectory(for: self)
        let rig = ActRig(features: Self.capable)
        rig.putAtAct()
        let (drafts, url) = draftStore(rig, in: directory)
        let actions = await rig.makeActions(drafts: drafts)
        actions.update(imageLimits: Self.gate)
        let s = Setup(rig: rig, actions: actions)
        let picture = pic(1)

        let id = try await sendPictures(s, [picture])
        XCTAssertEqual(try message(s, id).text, ActCopy.imageOnlyText)
        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertEqual(actions.draft, "")
        XCTAssertEqual(actions.imageTray.images.map(\.id), [picture.id], "the picture itself does come back")
        drafts.flush()
        let stored = (try? Data(contentsOf: url)) ?? Data()
        XCTAssertNil(stored.range(of: Data("(image attached)".utf8)), "never written to the draft store")
        XCTAssertTrue((drafts.load(host: "studio", tag: "cody-1") ?? "").isEmpty)
    }

    func testWithTypedTextAndAPictureNotSentPutsTheTypedTextBack() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "hello", [pic(1)])

        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertEqual(s.actions.draft, "hello")
        XCTAssertEqual(s.actions.imageTray.images.count, 1)
    }

    func testRemovingTheReturnedPictureOfAPicturesOnlyMessageLeavesNothingToSend() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, [pic(1)])
        feed(s, id, .refused, reason: .rateLimited)
        XCTAssertEqual(s.actions.draft, "")

        s.actions.removeImage(at: 0)

        XCTAssertEqual(s.actions.draft, "")
        let before = sendFrames(s).count
        XCTAssertEqual(s.actions.send(text: s.actions.draft), .invalid(.empty),
                       "the literal image text can never be sent from the box")
        await actSettle()
        XCTAssertEqual(sendFrames(s).count, before)
    }

    // MARK: - Pictures the Mac cannot take now

    func testTheTrayHasNoProblemWhenItIsEmptyOrFits() async {
        let s = await makeSetup()
        XCTAssertNil(s.actions.trayProblem)

        s.actions.attach(pic(1))
        s.actions.attach(pic(2))

        XCTAssertNil(s.actions.trayProblem)
    }

    func testPicturesWaitingForAPrimaryThatStoppedListingThemIsNotTakingPictures() async {
        let s = await makeSetup()
        s.actions.attach(pic(1))
        s.rig.transport.features = ["act"]

        XCTAssertEqual(s.actions.trayProblem, .notTakingPictures)
    }

    func testPicturesWaitingForAHostThatStoppedTakingThemIsNotTakingPictures() async {
        let s = await makeSetup()
        s.actions.attach(pic(1))
        s.actions.update(imageLimits: nil)

        XCTAssertEqual(s.actions.trayProblem, .notTakingPictures)
    }

    func testAnEmptyTrayHasNoProblemEvenWhereThePrimaryOrHostDoNotTakePictures() async {
        let s = await makeSetup(features: ["act"], gate: nil)

        XCTAssertNil(s.actions.trayProblem)
    }

    func testAGateThatLowersTheCountLeavesTheTrayOverTheLimitsAndSaysSo() async {
        let s = await makeSetup()
        s.actions.attach(pic(1)); s.actions.attach(pic(2))

        s.actions.update(imageLimits: ImageLimitsWire(maxImages: 1, maxImageBytes: 1_048_576,
                                                      maxTotalBytes: 1_572_864, maxEdgePx: 2048))

        XCTAssertEqual(s.actions.trayProblem, .overLimits)
        XCTAssertFalse(s.actions.imageTray.fitsLimits)
        XCTAssertEqual(s.actions.imageTray.images.count, 2, "nothing is thrown away")
    }

    func testAGateThatLowersTheSizeBelowAWaitingPictureLeavesTheTrayOverTheLimits() async {
        let s = await makeSetup()
        s.actions.attach(pic(1, bytes: 600_000))

        s.actions.update(imageLimits: ImageLimitsWire(maxImages: 3, maxImageBytes: 500_000,
                                                      maxTotalBytes: 1_572_864, maxEdgePx: 2048))

        XCTAssertEqual(s.actions.trayProblem, .overLimits)
    }

    func testSendWithPicturesThatNoLongerFitSendsNothingKeepsTheTrayAndSaysSo() async {
        let s = await makeSetup()
        s.actions.attach(pic(1)); s.actions.attach(pic(2))
        s.actions.update(imageLimits: ImageLimitsWire(maxImages: 1, maxImageBytes: 1_048_576,
                                                      maxTotalBytes: 1_572_864, maxEdgePx: 2048))

        XCTAssertEqual(s.actions.send(text: "look"), .picturesOverLimits)

        await actSettle()
        XCTAssertEqual(s.rig.authenticator.callCount, 0, "no prompt")
        XCTAssertTrue(s.rig.transport.sent.isEmpty)
        XCTAssertTrue(s.actions.messages.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 2, "the tray is kept so he can remove")
    }

    func testRemovingPicturesUntilTheTrayFitsMakesSendWorkAgainWithThoseThatRemain() async throws {
        let s = await makeSetup()
        s.actions.attach(pic(1)); s.actions.attach(pic(2))
        s.actions.update(imageLimits: ImageLimitsWire(maxImages: 1, maxImageBytes: 1_048_576,
                                                      maxTotalBytes: 1_572_864, maxEdgePx: 2048))
        XCTAssertEqual(s.actions.send(text: "look"), .picturesOverLimits)

        s.actions.removeImage(at: 1)

        XCTAssertNil(s.actions.trayProblem)
        XCTAssertEqual(s.actions.send(text: "look"), .started)
        await actEventually("the message appears") { !s.actions.messages.isEmpty }
        XCTAssertEqual(try XCTUnwrap(s.actions.messages.first).envelope.kind, .sendImages)
        XCTAssertEqual((sendFrames(s).first?["images"] as? [Any])?.count, 1)
    }

    func testSendWithPicturesTheMacIsNotTakingSendsNothingKeepsTheTrayAndRemovingThemSendsTheTextAlone() async throws {
        let s = await makeSetup()
        s.actions.attach(pic(1))
        s.actions.update(imageLimits: nil)

        XCTAssertEqual(s.actions.send(text: "hello"), .imagesUnavailable(.hostTooOld))
        await actSettle()
        XCTAssertTrue(s.rig.transport.sent.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 1, "kept")

        s.actions.removeImage(at: 0)

        XCTAssertNil(s.actions.trayProblem)
        XCTAssertEqual(s.actions.send(text: "hello"), .started)
        await actEventually("the message appears") { !s.actions.messages.isEmpty }
        XCTAssertEqual(try XCTUnwrap(s.actions.messages.first).envelope.kind, .send)
        XCTAssertNil(sendFrames(s).first?["images"])
    }

    // MARK: - Picture bytes outlive neither the retry window nor a final answer

    func testPictureBytesAreDroppedOnceTheRetryWindowHasPassedAndTheThumbnailsStay() async throws {
        for trigger in ["checkOverdue", "didBecomeActive"] {
            let s = await makeSetup()
            let id = try await sendPictures(s, text: "look", [pic(1), pic(2)])
            feed(s, id, .refused, reason: .rateLimited)
            XCTAssertTrue(try message(s, id).envelope.carriesImageData, "the premise")

            s.rig.time.advance(seconds: 111)
            if trigger == "checkOverdue" { s.actions.checkOverdue() } else { s.actions.didBecomeActive() }

            let after = try message(s, id)
            XCTAssertFalse(after.envelope.carriesImageData, trigger)
            XCTAssertFalse(s.actions.canRetry(after), trigger)
            XCTAssertEqual(after.images.count, 2, "the row still draws its thumbnails (\(trigger))")
        }
    }

    func testAMessageThatMayHaveReachedAlsoDropsItsPictureBytesOnceTheWindowHasPassed() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        feed(s, id, .lost, reason: .mayHaveReached)
        XCTAssertTrue(try message(s, id).envelope.carriesImageData)

        s.rig.time.advance(seconds: 111)
        s.actions.checkOverdue()

        XCTAssertFalse(try message(s, id).envelope.carriesImageData)
        XCTAssertEqual(try message(s, id).state, .notSent(.mayHaveReached))
        XCTAssertEqual(try message(s, id).images.count, 1)
    }

    func testPictureBytesAreKeptWithinTheWindow() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        feed(s, id, .refused, reason: .rateLimited)

        s.rig.time.advance(seconds: 100)
        s.actions.checkOverdue()
        s.actions.didBecomeActive()

        XCTAssertTrue(try message(s, id).envelope.carriesImageData)
        XCTAssertTrue(try canRetry(s, id))
    }

    func testWhichRefusalsCanNeverSucceedOnResend() {
        let final: [NotSentReason] = [.revoked, .notAccepted, .expired, .egressMetadata, .slashCommand,
                                      .fileMention, .tooLong, .empty, .tooManyImages, .imageTooLarge,
                                      .imageUnreadable]
        let retriable: [NotSentReason] = [.noConnection, .hostUnreachable, .focusClosed, .rateLimited,
                                          .stoppedOnHost, .couldNotDeliver, .mayHaveReached]
        for reason in final { XCTAssertTrue(reason.cannotSucceedOnResend, "\(reason)") }
        for reason in retriable { XCTAssertFalse(reason.cannotSucceedOnResend, "\(reason)") }
    }

    func testAPictureMessageRefusedForGoodHoldsNoBytesHasNoRetryAndKeepsItsOwnWords() async throws {
        let table: [(ActRefusalReason, String)] = [
            (.imageTooLarge, "Too large for studio: send fewer pictures"),
            (.tooManyImages, "At most 3 pictures in one message"),
            (.imageUnreadable, "studio couldn't read a picture"),
        ]
        for (reason, words) in table {
            let s = await makeSetup()
            let id = try await sendPictures(s, text: "look", [pic(1)])

            feed(s, id, .refused, reason: reason)

            let after = try message(s, id)
            XCTAssertFalse(after.envelope.carriesImageData, "\(reason)")
            XCTAssertFalse(s.actions.canRetry(after), "\(reason)")
            XCTAssertEqual(s.actions.statusText(for: after), words)
            XCTAssertEqual(after.images.count, 1)
        }
    }

    func testAPictureMessageRefusedForGoodStillHasNothingToRetryAfterEverythingElse() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        feed(s, id, .refused, reason: .revoked)

        XCTAssertFalse(try message(s, id).envelope.carriesImageData)
        s.actions.retry(id: id)
        await actSettle()
        XCTAssertEqual(sendFrames(s).count, 1)
    }

    func testWhenTheResendsAreSpentTheEnvelopeDropsItsBytesAndThePicturesStillGoBackToAnEmptyTray() async throws {
        let s = await makeSetup()
        let picture = pic(1)
        let id = try await sendPictures(s, text: "look", [picture])
        feed(s, id, .refused, reason: .rateLimited)
        await retryAndWait(s, id, frames: 2)
        feed(s, id, .refused, reason: .rateLimited)
        await retryAndWait(s, id, frames: 3)
        XCTAssertFalse(try message(s, id).envelope.carriesImageData, "the last allowed send has gone")

        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertFalse(try message(s, id).envelope.carriesImageData)
        XCTAssertEqual(s.actions.imageTray.images.map(\.id), [picture.id], "he can still re-attach them as a new message")
        XCTAssertEqual(try message(s, id).images.count, 1)
    }

    // MARK: - dropPictureBytes

    func testDroppingPictureBytesClearsTheTrayAndEveryMessagesBytesButKeepsThumbnailsAndTextRetry() async throws {
        let s = await makeSetup()
        let pictureId = try await sendPictures(s, text: "look", [pic(1), pic(2)])
        feed(s, pictureId, .refused, reason: .rateLimited)
        s.actions.removeImage(at: 1); s.actions.removeImage(at: 0)     // the next message is text only
        XCTAssertEqual(s.actions.send(text: "plain"), .started)
        await actEventually("the text message appears") { s.actions.messages.count == 2 }
        let textId = try XCTUnwrap(s.actions.messages.last?.id)
        feed(s, textId, .refused, reason: .rateLimited)
        s.actions.attach(pic(3))
        XCTAssertFalse(s.actions.imageTray.isEmpty)

        s.actions.dropPictureBytes()

        XCTAssertTrue(s.actions.imageTray.isEmpty)
        let dropped = try message(s, pictureId)
        XCTAssertFalse(dropped.envelope.carriesImageData)
        XCTAssertEqual(dropped.images.count, 2, "thumbnails stay")
        XCTAssertFalse(s.actions.canRetry(dropped))
        XCTAssertEqual(s.actions.statusText(for: dropped), ActCopy.notSentNoRetry)
        XCTAssertTrue(s.actions.canRetry(try message(s, textId)), "a text message has no picture bytes to lose")
    }

    func testDroppingPictureBytesOfAMessageThatMayHaveReachedKeepsItsOwnStatusLine() async throws {
        let s = await makeSetup()
        let id = try await sendPictures(s, text: "look", [pic(1)])
        feed(s, id, .lost, reason: .mayHaveReached)

        s.actions.dropPictureBytes()

        XCTAssertFalse(try message(s, id).envelope.carriesImageData)
        XCTAssertFalse(try canRetry(s, id))
        XCTAssertEqual(s.actions.statusText(for: try message(s, id)), ActCopy.mayHaveReached("studio"))
        XCTAssertTrue(OutgoingRow.controls(for: try message(s, id), canRetry: false).showsCopy)
    }

    func testDroppingPictureBytesLeavesTheDraftTextAlone() async {
        let s = await makeSetup()
        s.actions.draft = "keep this"
        s.actions.attach(pic(1))

        s.actions.dropPictureBytes()

        XCTAssertEqual(s.actions.draft, "keep this")
        XCTAssertTrue(s.actions.imageTray.isEmpty)
    }
}
