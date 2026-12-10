// NostromoKit — HostedChatActionsSourceHostLineTests.swift
//
// "Send this screen" into a session on another Mac: the message says whose content the picture shows.
// The stack is the one `HostedChatActionsImagesTests` uses (the destination there is "studio"). The
// pure rules are in `SourceHostLineTests`. What these guard:
//   * a screenshot that showed another host's content sends the line after what he typed, as part of
//     the message text; what the tray previews (`sourceHostLine`, `outgoingText`) is what is signed, what
//     goes on the wire and what the row shows;
//   * only the destination's own content (or none) adds nothing: the text is as typed, and a
//     pictures-only message is still "(image attached)"; nothing typed with a line is the line alone;
//   * a photo or a pasted picture never adds a line, whatever hosts it was given;
//   * removing the picture removes its line;
//   * the line counts toward the 8,000-scalar limit: over it is refused with nothing sent and Send is
//     off, exactly at it is allowed;
//   * a Not sent message puts the typed text (not the line) back with the picture, which still previews
//     its line; Retry re-sends the identical envelope; sending again from the box does not double the
//     line; a message that is only the line puts nothing in the box;
//   * a draft restored with no picture has no line;
//   * the same picture reads differently for a different destination;
//   * a slash command with a picture is still refused.

import XCTest
@testable import NostromoKit

@MainActor
final class HostedChatActionsSourceHostLineTests: XCTestCase {

    private static let gate = ImageLimitsWire(maxImages: 3, maxImageBytes: 1_048_576, maxTotalBytes: 1_572_864,
                                              maxEdgePx: 2048)
    private static let capable: Set<String> = ["act", "device_act_images_v1"]
    private static let kobeLine = "The screenshot shows content from kobe."

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
    }

    private func makeSetup(hostsAccepted: [String] = ["studio"]) async -> Setup {
        let rig = ActRig(features: Self.capable)
        rig.putAtAct(hostsAccepted: hostsAccepted)
        let actions = await rig.makeActions()
        actions.update(imageLimits: Self.gate)
        return Setup(rig: rig, actions: actions)
    }

    /// A picture whose screen showed `hosts` (as `source` says it was taken).
    private func sat(_ names: String...) -> Set<ShownHost> { Set(names.map(ShownHost.satellite)) }

    private func pic(_ fill: UInt8 = 1, hosts: Set<ShownHost> = [], source: ImageSource = .appScreen) -> PreparedImage {
        ImageFixtures.prepared(bytes: 2_000, fill: fill, source: source).withShownHosts(hosts)
    }

    private func attach(_ s: Setup, _ pictures: [PreparedImage]) {
        for picture in pictures { XCTAssertEqual(s.actions.attach(picture), .attached) }
    }

    /// Taps Send with `text` and waits for the message; returns its id.
    @discardableResult
    private func send(_ s: Setup, text: String) async throws -> String {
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

    private func frameText(_ frame: [String: Any]) -> String? { frame["text"] as? String }

    /// Whether the frame's signature is over a `send_images` body of `text` and `images`.
    private func verifies(_ s: Setup, _ frame: [String: Any], host: String = "studio", text: String,
                          images: [PreparedImage]) throws -> Bool {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        let id = try XCTUnwrap(proof["action_id"] as? String)
        let at = try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
        let sig = try XCTUnwrap(proof["sig"] as? String)
        let bytes = try ActProof.actionBytes(kind: .sendImages, deviceId: s.rig.credential.deviceId, host: host,
                                             tag: "cody-1", actionId: id, createdAtMs: at,
                                             body: ActProof.sendImagesBody(text: text, images: images))
        return actVerifies(signature: sig, over: bytes, publicKeyX963: s.rig.publicKeyX963)
    }

    private func scalars(_ text: String) -> Int { text.unicodeScalars.count }

    // MARK: - A screenshot of another host's content

    func testAScreenshotOfAnotherHostsContentSendsTheLineAfterTheTypedTextAndPreviewedIsSignedIsTheRow() async throws {
        let s = await makeSetup()
        let typed = "look at this"
        let picture = pic(hosts: sat("kobe"))
        s.actions.draft = typed
        attach(s, [picture])
        let expected = typed + "\n" + Self.kobeLine

        XCTAssertEqual(s.actions.sourceHostLine, Self.kobeLine)
        XCTAssertEqual(s.actions.outgoingText, expected)
        let previewed = s.actions.outgoingText

        let id = try await send(s, text: typed)

        let sent = try message(s, id)
        XCTAssertEqual(sent.text, previewed, "the row shows what was previewed")
        XCTAssertEqual(sent.text, expected)
        XCTAssertEqual(sent.envelope.kind, .sendImages)
        let frame = try XCTUnwrap(sendFrames(s).first)
        XCTAssertEqual(frameText(frame), previewed, "the wire carries what was previewed")
        XCTAssertTrue(try verifies(s, frame, text: previewed, images: [picture]),
                      "the signature is over the text with the line")
        XCTAssertFalse(try verifies(s, frame, text: typed, images: [picture]),
                       "not over the typed text alone")
        XCTAssertEqual(s.rig.transport.sentTypes, ["device_act_send"], "one frame")
        XCTAssertEqual(s.actions.draft, "")
        XCTAssertTrue(s.actions.imageTray.isEmpty)
        XCTAssertNil(s.actions.sourceHostLine, "no picture waits, so no line")
        XCTAssertEqual(s.actions.outgoingText, "")
    }

    func testTheLineIsTheLastLineOfTheMessageOnItsOwn() async throws {
        let s = await makeSetup()
        attach(s, [pic(hosts: sat("kobe"))])

        let id = try await send(s, text: "first line\nsecond line")

        let lines = try message(s, id).text.components(separatedBy: "\n")
        XCTAssertEqual(lines, ["first line", "second line", Self.kobeLine])
    }

    func testAScreenshotOfTwoOtherHostsNamesBothInOneLine() async throws {
        let s = await makeSetup()
        attach(s, [pic(hosts: sat("sendai", "kobe"))])

        let id = try await send(s, text: "compare")

        XCTAssertEqual(try message(s, id).text, "compare\nThe screenshot shows content from kobe and sendai.")
    }

    // MARK: - Nothing typed

    func testNothingTypedWithALineSendsTheLineAloneNotTheImageOnlyText() async throws {
        let s = await makeSetup()
        let picture = pic(hosts: sat("kobe"))
        attach(s, [picture])
        XCTAssertEqual(s.actions.outgoingText, Self.kobeLine, "previewed")

        let id = try await send(s, text: "")

        let sent = try message(s, id)
        XCTAssertEqual(sent.text, Self.kobeLine)
        XCTAssertNotEqual(sent.text, ActCopy.imageOnlyText)
        let frame = try XCTUnwrap(sendFrames(s).first)
        XCTAssertEqual(frameText(frame), Self.kobeLine)
        XCTAssertTrue(try verifies(s, frame, text: Self.kobeLine, images: [picture]))
    }

    func testBlankTextWithALineIsAlsoTheLineAlone() async throws {
        let s = await makeSetup()
        attach(s, [pic(hosts: sat("kobe"))])

        let id = try await send(s, text: "  \n ")

        XCTAssertEqual(try message(s, id).text, Self.kobeLine)
    }

    // MARK: - No line

    func testAScreenshotOfOnlyTheDestinationHostSendsExactlyWhatHeTyped() async throws {
        let s = await makeSetup()
        let typed = "what is wrong here?"
        attach(s, [pic(hosts: sat("studio"))])
        XCTAssertNil(s.actions.sourceHostLine)
        s.actions.draft = typed
        XCTAssertEqual(s.actions.outgoingText, typed)

        let id = try await send(s, text: typed)

        XCTAssertEqual(try message(s, id).text, typed)
        XCTAssertEqual(frameText(try XCTUnwrap(sendFrames(s).first)), typed)
    }

    func testAScreenshotOfOnlyTheDestinationHostWithNothingTypedIsStillTheImageOnlyText() async throws {
        let s = await makeSetup()
        attach(s, [pic(hosts: sat("studio"))])
        XCTAssertNil(s.actions.sourceHostLine)
        XCTAssertEqual(s.actions.outgoingText, "(image attached)")

        let id = try await send(s, text: "")

        XCTAssertEqual(try message(s, id).text, "(image attached)")
        XCTAssertEqual(frameText(try XCTUnwrap(sendFrames(s).first)), "(image attached)")
    }

    func testAScreenshotThatShowedNoHostContentAddsNoLine() async throws {
        let s = await makeSetup()
        attach(s, [pic(hosts: [])])

        XCTAssertNil(s.actions.sourceHostLine)
        let id = try await send(s, text: "settings look odd")

        XCTAssertEqual(try message(s, id).text, "settings look odd")
    }

    func testAPhotoOrAPastedPictureNeverAddsALineEvenWhenGivenHosts() async throws {
        for source in [ImageSource.photo, .pasted] {
            let typedSetup = await makeSetup()
            attach(typedSetup, [pic(hosts: sat("kobe"), source: source)])
            XCTAssertNil(typedSetup.actions.sourceHostLine, "\(source)")
            typedSetup.actions.draft = "a caption"
            XCTAssertEqual(typedSetup.actions.outgoingText, "a caption", "\(source)")
            let id = try await send(typedSetup, text: "a caption")
            XCTAssertEqual(try message(typedSetup, id).text, "a caption", "\(source)")
            XCTAssertEqual(frameText(try XCTUnwrap(sendFrames(typedSetup).first)), "a caption", "\(source)")

            let onlySetup = await makeSetup()
            attach(onlySetup, [pic(hosts: sat("kobe"), source: source)])
            XCTAssertEqual(onlySetup.actions.outgoingText, "(image attached)", "\(source)")
            let onlyId = try await send(onlySetup, text: "")
            XCTAssertEqual(try message(onlySetup, onlyId).text, "(image attached)", "\(source)")
            XCTAssertEqual(frameText(try XCTUnwrap(sendFrames(onlySetup).first)), "(image attached)", "\(source)")
        }
    }

    func testAPhotoWithHostsAlongsideAScreenshotDoesNotAddItsHostsToTheLine() async throws {
        let s = await makeSetup()
        attach(s, [pic(1, hosts: sat("tokyo"), source: .photo), pic(2, hosts: sat("kobe"), source: .appScreen)])

        let id = try await send(s, text: "both")

        XCTAssertEqual(try message(s, id).text, "both\n" + Self.kobeLine)
    }

    func testATextOnlySendNeverHasALine() async throws {
        let s = await makeSetup()

        XCTAssertNil(s.actions.sourceHostLine)
        let id = try await send(s, text: "just words")

        XCTAssertEqual(try message(s, id).text, "just words")
        XCTAssertEqual(try message(s, id).envelope.kind, .send)
    }

    // MARK: - Removing the picture

    func testRemovingTheOnlyScreenshotTakesItsLineOutOfThePreview() async {
        let s = await makeSetup()
        s.actions.draft = "look"
        attach(s, [pic(hosts: sat("kobe"))])
        XCTAssertEqual(s.actions.outgoingText, "look\n" + Self.kobeLine, "the premise")

        s.actions.removeImage(at: 0)

        XCTAssertNil(s.actions.sourceHostLine)
        XCTAssertEqual(s.actions.outgoingText, "look")
    }

    func testRemovingOneOfTwoScreenshotsKeepsOnlyTheRemainingOnesHosts() async {
        let s = await makeSetup()
        attach(s, [pic(1, hosts: sat("kobe")), pic(2, hosts: sat("sendai"))])
        XCTAssertEqual(s.actions.sourceHostLine, "The screenshots show content from kobe and sendai.")

        s.actions.removeImage(at: 0)

        XCTAssertEqual(s.actions.sourceHostLine, "The screenshot shows content from sendai.")
        XCTAssertEqual(s.actions.outgoingText, "The screenshot shows content from sendai.")
    }

    // MARK: - The 8,000-scalar limit

    func testALineThatTakesTheMessageOverTheLimitIsRefusedWithNothingSentAndSendIsOff() async throws {
        let s = await makeSetup()
        let lineScalars = scalars(Self.kobeLine)
        let typed = String(repeating: "a", count: HostedChatActions.maxScalars - lineScalars) // + "\n" + line = 8,001
        XCTAssertLessThanOrEqual(scalars(typed), HostedChatActions.maxScalars, "the premise: he typed no more than the limit")
        s.actions.draft = typed
        attach(s, [pic(hosts: sat("kobe"))])
        XCTAssertEqual(scalars(s.actions.outgoingText), HostedChatActions.maxScalars + 1)

        XCTAssertEqual(s.actions.send(text: typed), .invalid(.tooLong))

        await actSettle()
        XCTAssertEqual(s.rig.authenticator.callCount, 0, "no prompt")
        XCTAssertTrue(s.rig.transport.sent.isEmpty, "nothing on the wire")
        XCTAssertTrue(s.actions.messages.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 1, "the picture waits")
        XCTAssertFalse(ComposerRules.sendEnabled(draft: typed, hasImages: true, picturesSendable: true,
                                                 sendInFlight: false, unlocking: false,
                                                 sourceLine: s.actions.sourceHostLine))
        XCTAssertTrue(ComposerRules.sendEnabled(draft: typed, hasImages: true, picturesSendable: true,
                                                sendInFlight: false, unlocking: false, sourceLine: nil),
                      "without the line the same text fits")
        XCTAssertEqual(ComposerRules.note(for: s.actions.outgoingText, host: "studio"), ActCopy.tooLong)
    }

    func testAMessageExactlyAtTheLimitWithItsLineIsAllowed() async throws {
        let s = await makeSetup()
        let lineScalars = scalars(Self.kobeLine)
        let typed = String(repeating: "a", count: HostedChatActions.maxScalars - 1 - lineScalars)
        s.actions.draft = typed
        attach(s, [pic(hosts: sat("kobe"))])
        XCTAssertEqual(scalars(s.actions.outgoingText), HostedChatActions.maxScalars, "the premise: exactly at the limit")
        XCTAssertTrue(ComposerRules.sendEnabled(draft: typed, hasImages: true, picturesSendable: true,
                                                sendInFlight: false, unlocking: false,
                                                sourceLine: s.actions.sourceHostLine))
        XCTAssertNil(ComposerRules.note(for: s.actions.outgoingText, host: "studio"))

        let id = try await send(s, text: typed)

        XCTAssertEqual(scalars(try message(s, id).text), HostedChatActions.maxScalars)
        XCTAssertEqual(frameText(try XCTUnwrap(sendFrames(s).first)), typed + "\n" + Self.kobeLine)
    }

    func testTheSameTypedTextWithoutALineIsSendableWhereTheLineWouldTakeItOver() async throws {
        let s = await makeSetup()
        let typed = String(repeating: "a", count: HostedChatActions.maxScalars - scalars(Self.kobeLine))
        attach(s, [pic(hosts: sat("studio"))])

        XCTAssertNil(s.actions.sourceHostLine)
        XCTAssertEqual(s.actions.send(text: typed), .started)
        await actEventually("the message appears") { !s.actions.messages.isEmpty }
    }

    func testSendEnabledWithNoLineBehavesAsBeforeForBlankTypedTextAndPictures() {
        XCTAssertTrue(ComposerRules.sendEnabled(draft: "", hasImages: true, picturesSendable: true,
                                                sendInFlight: false, unlocking: false, sourceLine: nil))
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "", hasImages: false, picturesSendable: true,
                                                 sendInFlight: false, unlocking: false, sourceLine: nil))
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "", hasImages: true, picturesSendable: false,
                                                 sendInFlight: false, unlocking: false, sourceLine: nil))
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "", hasImages: true, picturesSendable: true,
                                                 sendInFlight: true, unlocking: false, sourceLine: nil))
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "", hasImages: true, picturesSendable: true,
                                                 sendInFlight: false, unlocking: true, sourceLine: nil))
        XCTAssertTrue(ComposerRules.sendEnabled(draft: "", hasImages: true, picturesSendable: true,
                                                sendInFlight: false, unlocking: false,
                                                sourceLine: Self.kobeLine), "a line alone is a message")
    }

    // MARK: - Not sent and Retry

    func testANotSentMessagePutsTheTypedTextWithoutTheLineBackAndThePictureStillPreviewsItsLine() async throws {
        let s = await makeSetup()
        let typed = "look at this"
        s.actions.draft = typed
        attach(s, [pic(hosts: sat("kobe"))])
        let id = try await send(s, text: typed)
        XCTAssertEqual(try message(s, id).text, typed + "\n" + Self.kobeLine, "the premise")

        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertEqual(s.actions.draft, typed, "what he typed, not the line")
        XCTAssertEqual(s.actions.imageTray.images.count, 1)
        XCTAssertEqual(s.actions.imageTray.images.first?.shownHosts, sat("kobe"))
        XCTAssertEqual(s.actions.imageTray.images.first?.source, .appScreen)
        XCTAssertEqual(s.actions.sourceHostLine, Self.kobeLine)
        XCTAssertEqual(s.actions.outgoingText, typed + "\n" + Self.kobeLine, "the line is added once")
        XCTAssertEqual(try message(s, id).text, typed + "\n" + Self.kobeLine, "the row keeps what went")
    }

    func testRetryResendsTheIdenticalEnvelopeWithTheSameActionIdAndTextIncludingTheLine() async throws {
        let s = await makeSetup()
        let typed = "look at this"
        s.actions.draft = typed
        attach(s, [pic(hosts: sat("kobe"))])
        let id = try await send(s, text: typed)
        let first = try XCTUnwrap(sendFrames(s).first)
        feed(s, id, .refused, reason: .rateLimited)
        s.rig.time.advance(seconds: 60)

        s.actions.retry(id: id)

        await actEventually("the envelope goes again") { self.sendFrames(s).count == 2 }
        let frames = sendFrames(s)
        XCTAssertEqual(frameText(frames[1]), typed + "\n" + Self.kobeLine)
        XCTAssertEqual(frameText(frames[1]), frameText(first))
        let ids = frames.map { ($0["proof"] as? [String: Any])?["action_id"] as? String }
        XCTAssertEqual(ids[1], ids[0], "the same action id")
        XCTAssertEqual(s.rig.transport.sendData("device_act_send")[0], s.rig.transport.sendData("device_act_send")[1])
        XCTAssertEqual(try message(s, id).text, typed + "\n" + Self.kobeLine)
        XCTAssertEqual(s.actions.messages.count, 1)
    }

    func testSendingAgainFromTheBoxAfterANotSentMessageAddsTheLineOnceNotTwice() async throws {
        let s = await makeSetup()
        let typed = "look at this"
        s.actions.draft = typed
        attach(s, [pic(hosts: sat("kobe"))])
        let id = try await send(s, text: typed)
        feed(s, id, .refused, reason: .rateLimited)
        XCTAssertEqual(s.actions.draft, typed, "the premise")

        let again = try await send(s, text: s.actions.draft)

        XCTAssertNotEqual(again, id, "a new message")
        XCTAssertEqual(try message(s, again).text, typed + "\n" + Self.kobeLine)
        XCTAssertEqual(frameText(try XCTUnwrap(sendFrames(s).last)), typed + "\n" + Self.kobeLine)
    }

    func testAMessageThatWasOnlyTheLineAndIsNotSentPutsNothingInTheBox() async throws {
        let s = await makeSetup()
        attach(s, [pic(hosts: sat("kobe"))])
        let id = try await send(s, text: "")
        XCTAssertEqual(try message(s, id).text, Self.kobeLine, "the premise")

        feed(s, id, .refused, reason: .rateLimited)

        XCTAssertEqual(s.actions.draft, "", "the line is never put in the box as if he had typed it")
        XCTAssertEqual(s.actions.imageTray.images.count, 1, "the picture comes back")
        XCTAssertEqual(s.actions.outgoingText, Self.kobeLine)
    }

    // MARK: - A restored draft

    func testADraftRestoredWithNoPictureHasNoLine() async throws {
        let directory = try actTemporaryDirectory(for: self)
        let rig = ActRig(features: Self.capable)
        rig.putAtAct()
        let drafts = ActDraftStore(url: directory.appendingPathComponent("act-drafts.json"),
                                   now: { [time = rig.time] in time.date })
        let first = await rig.makeActions(drafts: drafts)
        first.update(imageLimits: Self.gate)
        first.draft = "half-written thought"
        XCTAssertEqual(first.attach(pic(hosts: sat("kobe"))), .attached)
        XCTAssertEqual(first.sourceHostLine, Self.kobeLine, "the premise: the first box had a line")
        drafts.flush()

        let restored = await rig.makeActions(drafts: drafts)

        XCTAssertEqual(restored.draft, "half-written thought", "the premise: the draft came back")
        XCTAssertTrue(restored.imageTray.isEmpty, "the picture did not")
        XCTAssertEqual(restored.outgoingText, "half-written thought")
        XCTAssertNil(restored.sourceHostLine)
    }

    // MARK: - The destination decides

    func testTheSamePictureNamesTheOtherHostForEachDestination() async throws {
        let s = await makeSetup(hostsAccepted: ["studio", "kobe"])
        let toKobe = await s.rig.makeActions(host: "kobe")
        toKobe.update(imageLimits: Self.gate)
        let shown = sat("kobe", "studio")
        XCTAssertEqual(s.actions.attach(pic(hosts: shown)), .attached)
        XCTAssertEqual(toKobe.attach(pic(hosts: shown)), .attached)

        XCTAssertEqual(s.actions.sourceHostLine, "The screenshot shows content from kobe.", "to studio: kobe only")
        XCTAssertEqual(toKobe.sourceHostLine, "The screenshot shows content from studio.", "to kobe: studio only")

        toKobe.draft = "from kobe's session"
        XCTAssertEqual(toKobe.send(text: "from kobe's session"), .started)
        await actEventually("the message appears") { !toKobe.messages.isEmpty }
        let frame = try XCTUnwrap(sendFrames(s).first)
        XCTAssertEqual(frame["host"] as? String, "kobe")
        XCTAssertEqual(frameText(frame), "from kobe's session\nThe screenshot shows content from studio.")
    }

    // MARK: - The primary host

    /// Sends `typed` with `pictures` waiting and `primaryName` set; returns what was previewed, after
    /// checking it is what the row shows, what the wire carries and what the signature is over.
    private func sentTextWhenPreviewed(primaryName: String?, pictures: [PreparedImage], typed: String = "look",
                                       file: StaticString = #filePath, line: UInt = #line) async throws -> String {
        let s = await makeSetup()
        s.actions.primaryHostName = primaryName
        attach(s, pictures)
        s.actions.draft = typed
        let previewed = s.actions.outgoingText

        let id = try await send(s, text: typed)

        XCTAssertEqual(try message(s, id).text, previewed, "the row shows what was previewed", file: file, line: line)
        let frame = try XCTUnwrap(sendFrames(s).first, file: file, line: line)
        XCTAssertEqual(frameText(frame), previewed, "the wire carries what was previewed", file: file, line: line)
        XCTAssertTrue(try verifies(s, frame, text: previewed, images: pictures),
                      "the signature is over what was previewed", file: file, line: line)
        return previewed
    }

    func testAScreenshotOfThePrimaryNamesItByItsRealNameWhenThePhoneKnowsIt() async throws {
        let text = try await sentTextWhenPreviewed(primaryName: "sendai", pictures: [pic(hosts: [.primary])])

        XCTAssertEqual(text, "look\nThe screenshot shows content from sendai.")
    }

    func testAScreenshotOfThePrimaryCallsItThePrimaryHostWhenItsNameIsNotKnown() async throws {
        let text = try await sentTextWhenPreviewed(primaryName: nil, pictures: [pic(hosts: [.primary])])

        XCTAssertEqual(text, "look\nThe screenshot shows content from the primary host.")
    }

    func testAnInvalidPrimaryNameIsReplacedByThePhraseInThePreviewTheSignatureAndTheRow() async throws {
        let text = try await sentTextWhenPreviewed(primaryName: "This Mac", pictures: [pic(hosts: [.primary])])

        XCTAssertEqual(text, "look\nThe screenshot shows content from the primary host.")
        XCTAssertFalse(text.contains("This Mac"))
    }

    func testAPrimaryNamedLikeTheDestinationIsCalledThePrimaryHost() async throws {
        let text = try await sentTextWhenPreviewed(primaryName: "studio", pictures: [pic(hosts: [.primary])])

        XCTAssertEqual(text, "look\nThe screenshot shows content from the primary host.")
    }

    func testTheSessionsListInAllScopeSentToAnotherHostNamesTheOtherSatelliteAndThePrimary() async throws {
        let all = ScreenCaptureEligibility.shownHosts(of: [.list(hosts: ["studio", "kobe"], includesPrimary: true)])

        let named = try await sentTextWhenPreviewed(primaryName: "sendai", pictures: [pic(hosts: all)])
        let unnamed = try await sentTextWhenPreviewed(primaryName: nil, pictures: [pic(hosts: all)])

        XCTAssertEqual(named, "look\nThe screenshot shows content from kobe and sendai.", "studio is the destination")
        XCTAssertEqual(unnamed, "look\nThe screenshot shows content from kobe and the primary host.")
    }

    func testTwoScreenshotsOfTheSendersHostsAreSaidInThePluralAndSignedAsSent() async throws {
        let text = try await sentTextWhenPreviewed(primaryName: "sendai",
                                                   pictures: [pic(1, hosts: [.primary]), pic(2, hosts: sat("kobe"))])

        XCTAssertEqual(text, "look\nThe screenshots show content from kobe and sendai.")
    }

    func testAPhotosPictureBesideTheScreenshotOfThePrimaryKeepsTheLineSingular() async throws {
        let text = try await sentTextWhenPreviewed(
            primaryName: "sendai", pictures: [pic(1, hosts: [], source: .photo), pic(2, hosts: [.primary])])

        XCTAssertEqual(text, "look\nThe screenshot shows content from sendai.")
    }

    func testTheDisplayLabelForThePrimaryNeverGoesOutWhateverTheWayItReachedTheSend() async throws {
        for (primaryName, shown) in [("This Mac", Set<ShownHost>([.primary])), (nil, [.primary]),
                                     ("sendai", sat("This Mac").union([.primary])), (nil, sat("This Mac"))] {
            let text = try await sentTextWhenPreviewed(primaryName: primaryName, pictures: [pic(hosts: shown)])

            XCTAssertFalse(text.contains("This Mac"), "\(String(describing: primaryName)) \(shown): \(text)")
        }
    }

    func testChangingThePrimarysNameChangesThePreviewOfAPictureAlreadyInTheTray() async throws {
        let s = await makeSetup()
        attach(s, [pic(hosts: [.primary])])
        XCTAssertEqual(s.actions.sourceHostLine, "The screenshot shows content from the primary host.")

        s.actions.primaryHostName = "sendai"

        XCTAssertEqual(s.actions.sourceHostLine, "The screenshot shows content from sendai.")
    }

    // MARK: - Existing text rules still hold

    func testASlashCommandWithAScreenshotOfAnotherHostIsStillRefused() async {
        let s = await makeSetup()
        attach(s, [pic(hosts: sat("kobe"))])

        XCTAssertEqual(s.actions.send(text: "/clear"), .invalid(.slashCommand))

        await actSettle()
        XCTAssertEqual(s.rig.authenticator.callCount, 0)
        XCTAssertTrue(s.rig.transport.sent.isEmpty)
        XCTAssertTrue(s.actions.messages.isEmpty)
        XCTAssertEqual(s.actions.imageTray.images.count, 1)
    }
}
