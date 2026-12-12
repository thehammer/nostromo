// NostromoKit — ActViewModelsTests.swift
//
// The pure view-model helpers of the Act tier (they moved here from the iOS target so `swift test`
// reaches them): the composer's rules and notices, the hosted question card's display, the outgoing
// message row's visibility and controls, and the grant sheet's model and words. They decide what the
// operator reads and whether Send may be tapped; none touches the network or the Secure Enclave.
// What these guard:
//   * the composer: the counter from 7,000 scalars, the notes, the text rule, and Send being off while
//     a send is in flight or the session is unlocking; the notice that stands in the box's place, by
//     availability and phase, and never "No connection" for a device that simply cannot send;
//   * the question card: the display for every state, an answer in flight reading as Sending, a
//     failed answer reading as failed only when nothing is in flight, "Answered on <surface>" with no
//     dangling colon when there is no choice, and what may be tapped;
//   * the outgoing rows: a delivered message hides once the host's turn shows it, and the controls a
//     Not sent row offers (Retry only when Kit says it would work, Copy, a confirmed Dismiss for "may
//     have reached");
//   * the grant sheet: the phase and what each phase shows, never an existing key's fingerprint
//     before Allow, and the words.

import XCTest
@testable import NostromoKit

@MainActor
final class ActViewModelsTests: XCTestCase {

    // MARK: - Composer: counter

    func testCounterIsHiddenBelowSevenThousandScalars() {
        XCTAssertNil(ComposerRules.counterText(for: String(repeating: "a", count: 6_999)))
        XCTAssertEqual(ComposerRules.counterFrom, 7_000)
    }

    func testCounterShowsFromSevenThousandScalars() {
        XCTAssertEqual(ComposerRules.counterText(for: String(repeating: "a", count: 7_000)), "7000 / 8000")
    }

    func testCounterShowsAtTheLimit() {
        XCTAssertEqual(ComposerRules.counterText(for: String(repeating: "a", count: 8_000)), "8000 / 8000")
    }

    func testCounterCountsUnicodeScalarsNotCharacters() {
        // "👨‍👩‍👧" is one character but five scalars (three people and two joiners).
        let family = "👨‍👩‍👧"
        XCTAssertEqual(family.count, 1)
        let text = String(repeating: family, count: 1_400)   // 7,000 scalars, 1,400 characters
        XCTAssertEqual(ComposerRules.counterText(for: text), "7000 / 8000")
        XCTAssertEqual(ComposerRules.scalarCount(text), 7_000)
    }

    func testScalarCountOfShortText() {
        XCTAssertEqual(ComposerRules.scalarCount(""), 0)
        XCTAssertEqual(ComposerRules.scalarCount("abc"), 3)
    }

    // MARK: - Composer: note and canSend

    func testSlashCommandNoteSaysItStaysOnTheHost() {
        XCTAssertEqual(ComposerRules.note(for: "/compact", host: "Studio"), ActCopy.slashCommandsStay("Studio"))
        XCTAssertEqual(ActCopy.slashCommandsStay("Studio"), "Slash commands stay on Studio")
    }

    func testTooLongNoteSaysSo() {
        XCTAssertEqual(ComposerRules.note(for: String(repeating: "a", count: 8_001), host: "Studio"), ActCopy.tooLong)
    }

    func testOrdinaryTextHasNoNote() {
        XCTAssertNil(ComposerRules.note(for: "please run the tests", host: "Studio"))
    }

    func testNoteIsEmptyAtExactlyTheLimit() {
        XCTAssertNil(ComposerRules.note(for: String(repeating: "a", count: 8_000), host: "Studio"))
    }

    func testBlankTextHasNoNote() {
        XCTAssertNil(ComposerRules.note(for: "", host: "Studio"))
        XCTAssertNil(ComposerRules.note(for: "   ", host: "Studio"))
    }

    func testSendIsOffForBlankText() {
        XCTAssertFalse(ComposerRules.canSend(""))
        XCTAssertFalse(ComposerRules.canSend("  \n\t "))
    }

    func testSendIsOffForASlashCommand() {
        XCTAssertFalse(ComposerRules.canSend("/clear"))
    }

    func testSendIsOffOneScalarOverTheLimit() {
        XCTAssertFalse(ComposerRules.canSend(String(repeating: "a", count: 8_001)))
    }

    func testSendIsOnAtExactlyTheLimit() {
        XCTAssertTrue(ComposerRules.canSend(String(repeating: "a", count: 8_000)))
    }

    func testSendLimitCountsScalarsNotCharacters() {
        // 1,601 five-scalar characters is 8,005 scalars: too long although only 1,601 characters.
        XCTAssertFalse(ComposerRules.canSend(String(repeating: "👨‍👩‍👧", count: 1_601)))
        XCTAssertTrue(ComposerRules.canSend(String(repeating: "👨‍👩‍👧", count: 1_600)))
    }

    func testSendIsOnForOrdinaryText() {
        XCTAssertTrue(ComposerRules.canSend("please run the tests"))
    }

    func testTheComposerAgreesWithTheKitsOwnRuleForTheText() {
        for text in ["", "  ", "/x", "ok", String(repeating: "a", count: 8_001), String(repeating: "a", count: 8_000)] {
            XCTAssertEqual(ComposerRules.canSend(text), HostedChatActions.problem(with: text) == nil, "\"\(text.prefix(10))\"")
        }
    }

    // MARK: - Composer: Send enabled

    func testSendIsEnabledForSendableTextWithNothingInFlightAndNoPrompt() {
        XCTAssertTrue(ComposerRules.sendEnabled(draft: "go", hasImages: false, picturesSendable: true, sendInFlight: false, unlocking: false, sourceLine: nil))
    }

    func testSendIsDisabledWhileASendIsInFlight() {
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "go", hasImages: false, picturesSendable: true, sendInFlight: true, unlocking: false, sourceLine: nil))
    }

    func testSendIsDisabledWhileTheSessionIsUnlocking() {
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "go", hasImages: false, picturesSendable: true, sendInFlight: false, unlocking: true, sourceLine: nil))
    }

    func testSendIsDisabledWhenBothAreTrue() {
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "go", hasImages: false, picturesSendable: true, sendInFlight: true, unlocking: true, sourceLine: nil))
    }

    func testSendStaysDisabledForUnsendableTextWhateverElseIsTrue() {
        for draft in ["", "   ", "/clear", String(repeating: "a", count: 8_001)] {
            XCTAssertFalse(ComposerRules.sendEnabled(draft: draft, hasImages: false, picturesSendable: true, sendInFlight: false, unlocking: false, sourceLine: nil), "\"\(draft.prefix(10))\"")
        }
    }

    // MARK: - Composer: Send enabled with pictures

    func testSendIsEnabledForPicturesAloneWithABlankBox() {
        for draft in ["", "   ", "\n\t "] {
            XCTAssertTrue(ComposerRules.sendEnabled(draft: draft, hasImages: true, picturesSendable: true, sendInFlight: false, unlocking: false, sourceLine: nil),
                          "\"\(draft)\"")
        }
    }

    func testSendIsEnabledForPicturesWithSendableText() {
        XCTAssertTrue(ComposerRules.sendEnabled(draft: "what is this?", hasImages: true, picturesSendable: true, sendInFlight: false, unlocking: false, sourceLine: nil))
    }

    func testPicturesDoNotMakeTextThatCannotBeSentSendable() {
        for draft in ["/clear", "  /compact", String(repeating: "a", count: 8_001)] {
            XCTAssertFalse(ComposerRules.sendEnabled(draft: draft, hasImages: true, picturesSendable: true, sendInFlight: false, unlocking: false, sourceLine: nil),
                           "\"\(draft.prefix(10))\"")
        }
    }

    func testPicturesDoNotSwitchSendOnWhileASendIsInFlightOrThePromptIsUp() {
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "", hasImages: true, picturesSendable: true, sendInFlight: true, unlocking: false, sourceLine: nil))
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "", hasImages: true, picturesSendable: true, sendInFlight: false, unlocking: true, sourceLine: nil))
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "go", hasImages: true, picturesSendable: true, sendInFlight: true, unlocking: true, sourceLine: nil))
    }

    func testABlankBoxWithNoPicturesStaysOff() {
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "", hasImages: false, picturesSendable: true, sendInFlight: false, unlocking: false, sourceLine: nil))
        XCTAssertFalse(ComposerRules.sendEnabled(draft: "  \n", hasImages: false, picturesSendable: true, sendInFlight: false, unlocking: false, sourceLine: nil))
    }

    func testTextThatCanBeSentIsStillSendableWithNoPictures() {
        XCTAssertTrue(ComposerRules.sendEnabled(draft: "go", hasImages: false, picturesSendable: true, sendInFlight: false, unlocking: false, sourceLine: nil))
    }

    // MARK: - Pictures: words

    func testThePictureCountIsSaidInTheSingularAndThePlural() {
        XCTAssertEqual(PictureCountText.text(1), "1 picture")
        XCTAssertEqual(PictureCountText.text(2), "2 pictures")
        XCTAssertEqual(PictureCountText.text(3), "3 pictures")
    }

    func testTheWordsAboutPicturesAreExactAndTheDevicesNameIsNotInThem() {
        XCTAssertEqual(ActCopy.text(for: .tooManyImages, host: "studio", device: "Ada's iPhone"),
                       "At most 3 pictures in one message")
        XCTAssertEqual(ActCopy.text(for: .imageTooLarge, host: "studio", device: "Ada's iPhone"),
                       "Too large for studio: send fewer pictures")
        XCTAssertEqual(ActCopy.text(for: .imageUnreadable, host: "studio", device: "Ada's iPhone"),
                       "studio couldn't read a picture")
        XCTAssertEqual(ActCopy.couldNotReadPicture, "Couldn't read that picture")
        XCTAssertEqual(ActCopy.pictureTooLarge, "That picture is too large to send")
        XCTAssertEqual(ActCopy.atMostThreePictures, "At most 3 pictures in one message")
        XCTAssertEqual(ActCopy.picturesTooLargeTogether, "These pictures are too large together: remove one")
        XCTAssertEqual(ActCopy.couldNotCaptureScreen, "Couldn't capture the screen")
        XCTAssertEqual(ActCopy.attachPicture, "Attach a picture")
        XCTAssertEqual(ActCopy.imageOnlyText, "(image attached)")
    }

    // MARK: - Pictures the Mac cannot take now

    func testSendIsOffWhilePicturesWaitThatTheMacCannotTakeWhateverTheText() {
        for draft in ["", "go", "what is this?"] {
            XCTAssertFalse(ComposerRules.sendEnabled(draft: draft, hasImages: true, picturesSendable: false,
                                                     sendInFlight: false, unlocking: false, sourceLine: nil), "\"\(draft)\"")
        }
    }

    func testTextAloneStaysSendableWhenPicturesCannotBeSentBecauseThereAreNone() {
        XCTAssertTrue(ComposerRules.sendEnabled(draft: "go", hasImages: false, picturesSendable: false,
                                                sendInFlight: false, unlocking: false, sourceLine: nil))
    }

    func testTheWordsOfAPictureProblemAreExactAndEachHasItsOwn() {
        XCTAssertEqual(ActCopy.notTakingPictures, "This Mac is not taking pictures right now. Remove them to send the text.")
        XCTAssertEqual(ActCopy.picturesOverLimits, "This Mac takes fewer or smaller pictures now. Remove some to send.")
        XCTAssertEqual(ActCopy.text(for: TrayProblem.notTakingPictures), ActCopy.notTakingPictures)
        XCTAssertEqual(ActCopy.text(for: TrayProblem.overLimits), ActCopy.picturesOverLimits)
    }

    // MARK: - Pictures: too narrow to read

    func testTheTooNarrowWordsAreExact() {
        XCTAssertEqual(ImageTrayWords.tooNarrow, "Too narrow to read after shrinking")
    }

    func testAPictureLabelSaysWhenItIsTooNarrowToReadAndOtherwiseIsUnchanged() {
        XCTAssertEqual(ImageTrayWords.itemLabel(index: 0, count: 2, source: .photo, tooNarrow: true),
                       "Picture 1 of 2, from Photos, too narrow to read after shrinking")
        XCTAssertEqual(ImageTrayWords.itemLabel(index: 0, count: 2, source: .photo, tooNarrow: false),
                       "Picture 1 of 2, from Photos")
        XCTAssertEqual(ImageTrayWords.itemLabel(index: 1, count: 2, source: .pasted),
                       "Picture 2 of 2, pasted", "the default is not flagged")
    }

    // MARK: - Pictures: when the attach control is offered

    func testPicturesAreOfferedOnlyOnAPersonalHostThatTakesThem() {
        XCTAssertTrue(PictureRules.offersAttach(hostEgress: .personal, attach: .ok))
    }

    func testPicturesAreNeverOfferedOnAWorkHostOrOneNeverHeardFromWhateverTheAttachCapabilitySays() {
        let attaches: [HostedChatActions.AttachAvailability] = [
            .ok, .primaryTooOld, .hostTooOld, .sendUnavailable(.watch), .sendUnavailable(.focusClosed),
        ]
        for attach in attaches {
            XCTAssertFalse(PictureRules.offersAttach(hostEgress: .work, attach: attach), "work \(attach)")
            XCTAssertFalse(PictureRules.offersAttach(hostEgress: nil, attach: attach), "unknown \(attach)")
        }
    }

    func testPicturesAreNotOfferedOnAPersonalHostThatCannotTakeThem() {
        let attaches: [HostedChatActions.AttachAvailability] = [
            .primaryTooOld, .hostTooOld, .sendUnavailable(.watch), .sendUnavailable(.notCurrent),
        ]
        for attach in attaches {
            XCTAssertFalse(PictureRules.offersAttach(hostEgress: .personal, attach: attach), "\(attach)")
        }
    }

    // MARK: - Composer: notice

    private func notice(_ availability: SendAvailability, phase: HostedChatStore.Phase = .live,
                        reason: String? = nil, mismatch: Bool = false,
                        primaryServesAct: Bool = true) -> String? {
        ComposerNotice.text(for: availability, phase: phase, deviceName: "iPhone", host: "Studio",
                            actDisabledReason: reason, mismatch: mismatch, primaryServesAct: primaryServesAct)
    }

    func testNoNoticeWhenTheDeviceMaySend() {
        XCTAssertNil(notice(.ok))
    }

    func testNoNoticeForAWatchDevice() {
        XCTAssertNil(notice(.watch))
    }

    func testNoNoticeForOkOrWatchInAnyPhase() {
        let phases: [HostedChatStore.Phase] = [.loading, .live, .staysOnHost(nil), .notCurrent(.noConnection)]
        for phase in phases {
            XCTAssertNil(notice(.ok, phase: phase), "\(phase)")
            XCTAssertNil(notice(.watch, phase: phase), "\(phase)")
        }
    }

    func testNoticeSaysTheHostHasNotAcceptedThisDevice() {
        XCTAssertEqual(notice(.notAccepted(host: "Studio")), "Studio has not accepted this iPhone")
        XCTAssertEqual(notice(.notAccepted(host: "Studio"), phase: .loading), "Studio has not accepted this iPhone",
                       "the phase does not change it")
    }

    func testNoticeSaysTheFocusNoLongerAcceptsMessages() {
        XCTAssertEqual(notice(.focusClosed), "This focus no longer accepts messages from devices")
        XCTAssertEqual(notice(.focusClosed, phase: .notCurrent(.hostUnreachable)),
                       "This focus no longer accepts messages from devices", "the phase does not change it")
    }

    func testNoticeForAnotherDeviceHavingConfirmedTheGrant() {
        XCTAssertEqual(notice(.noAct, mismatch: true), ActCopy.anotherDeviceConfirmed)
        XCTAssertEqual(ActCopy.anotherDeviceConfirmed, "Another device confirmed this grant")
    }

    func testNoticeForNoActUsesTheStoresReasonWhenThereIsOne() {
        XCTAssertEqual(notice(.noAct, reason: "Face ID is off"), "Face ID is off")
    }

    func testMismatchBeatsTheReasonForNoAct() {
        XCTAssertEqual(notice(.noAct, reason: "Face ID is off", mismatch: true), ActCopy.anotherDeviceConfirmed)
    }

    // Guard: the composer shows the store's broken-key reason verbatim (`actDisabledReason` is passed
    // through for `.noAct`), so the operator is told to Withdraw and grant again, not "not available".
    func testNoticeForABrokenKeyShowsTheUnusableKeySentenceExactly() {
        let reason = ActCopy.keyUnusable(device: "iPhone")

        XCTAssertEqual(reason, "This iPhone's signing key can't be used. Withdraw and grant again.")
        XCTAssertEqual(notice(.noAct, reason: reason), "This iPhone's signing key can't be used. Withdraw and grant again.")
        XCTAssertNotEqual(notice(.noAct, reason: reason), ActCopy.sendingNotAvailable(device: "iPhone"))
    }

    // Guard: the mismatch alarm outranks the broken-key reason in the composer (`mismatch` is checked
    // before the reason), as it does in the store.
    func testMismatchBeatsTheBrokenKeyReason() {
        let reason = ActCopy.keyUnusable(device: "iPhone")

        XCTAssertEqual(notice(.noAct, reason: reason, mismatch: true), "Another device confirmed this grant")
    }

    func testMismatchBeatsAPrimaryThatDoesNotServeAct() {
        XCTAssertEqual(notice(.noAct, mismatch: true, primaryServesAct: false), ActCopy.anotherDeviceConfirmed)
    }

    func testTheStoresReasonBeatsAPrimaryThatDoesNotServeAct() {
        XCTAssertEqual(notice(.noAct, reason: "Unlock this iPhone to send", primaryServesAct: false),
                       "Unlock this iPhone to send")
    }

    func testNoticeForNoActWithNoReasonSaysSendingIsNotAvailableFromThisDevice() {
        XCTAssertEqual(notice(.noAct), "Sending isn't available from this iPhone")
        XCTAssertEqual(notice(.noAct), ActCopy.sendingNotAvailable(device: "iPhone"))
    }

    func testNoticeForAPrimaryThatDoesNotServeActSaysSendingIsNotAvailableNotNoConnection() {
        XCTAssertEqual(notice(.noAct, primaryServesAct: false), ActCopy.sendingNotAvailable(device: "iPhone"))
        XCTAssertNotEqual(notice(.noAct, primaryServesAct: false), ActCopy.noConnection)
    }

    func testNoActNeverSaysNoConnection() {
        let phases: [HostedChatStore.Phase] = [.loading, .live, .staysOnHost(nil), .notCurrent(.noConnection)]
        for phase in phases {
            for serves in [true, false] {
                XCTAssertNotEqual(notice(.noAct, phase: phase, primaryServesAct: serves), ActCopy.noConnection,
                                  "\(phase) serves=\(serves)")
            }
        }
    }

    func testSendingNotAvailableNamesTheDevice() {
        XCTAssertEqual(ActCopy.sendingNotAvailable(device: "Ada's iPad"), "Sending isn't available from this Ada's iPad")
    }

    func testLoadingCopy() {
        XCTAssertEqual(ActCopy.loading, "Loading")
    }

    func testNoticeWhileTheChatIsStillLoadingSaysLoading() {
        XCTAssertEqual(notice(.notCurrent, phase: .loading), ActCopy.loading)
        XCTAssertEqual(notice(.notCurrent, phase: .loading), "Loading")
    }

    func testNoticeForAFocusThatStaysOnTheHostSaysToAnswerThere() {
        XCTAssertEqual(notice(.notCurrent, phase: .staysOnHost(nil)), ReasonPhrases.answerOn(host: "Studio"))
        XCTAssertEqual(notice(.notCurrent, phase: .staysOnHost(nil)), ReasonPhrases.answerOn(host: "Studio"))
    }

    func testNoticeForNoConnectionSaysNoConnection() {
        XCTAssertEqual(notice(.notCurrent, phase: .notCurrent(.noConnection)), ActCopy.noConnection)
        XCTAssertEqual(notice(.notCurrent, phase: .notCurrent(.noConnection)), "No connection")
    }

    func testNoticeForAnUnreachableHostSaysSo() {
        XCTAssertEqual(notice(.notCurrent, phase: .notCurrent(.hostUnreachable)), ActCopy.hostUnreachable("Studio"))
        XCTAssertEqual(notice(.notCurrent, phase: .notCurrent(.hostUnreachable)), "Studio is not reachable")
    }

    func testNoticeForAHostThatDidNotAnswerSaysSo() {
        XCTAssertEqual(notice(.notCurrent, phase: .notCurrent(.noAnswer)), HostedChatCopy.noAnswer("Studio"))
        XCTAssertEqual(notice(.notCurrent, phase: .notCurrent(.noAnswer)), "Studio did not answer")
    }

    func testNoticeForABusyHostSaysSo() {
        XCTAssertEqual(notice(.notCurrent, phase: .notCurrent(.busy)), HostedChatCopy.busy("Studio"))
        XCTAssertEqual(notice(.notCurrent, phase: .notCurrent(.busy)), "Studio is busy. Try again in a moment.")
    }

    func testNoticeForNotCurrentWhileTheChatIsLiveSaysLoadingNotNoConnection() {
        XCTAssertEqual(notice(.notCurrent, phase: .live), ActCopy.loading)
        XCTAssertNotEqual(notice(.notCurrent, phase: .live), ActCopy.noConnection)
    }

    // MARK: - Hosted question card

    private func option(_ label: String, description: String = "") throws -> DaemonAskOption {
        let json = try JSONSerialization.data(withJSONObject: ["label": label, "description": description])
        return try JSONDecoder().decode(DaemonAskOption.self, from: json)
    }

    private func progress(_ state: ControlState) -> ControlProgress {
        ControlProgress(actionId: "act-1", state: state)
    }

    private func resolve(_ state: QuestionState?, progress: ControlProgress? = nil, canAnswer: Bool = true,
                         multiSelect: Bool = false, inFlight: Bool = false) -> HostedQuestionDisplay {
        HostedQuestionDisplay.resolve(state: state, progress: progress, canAnswer: canAnswer,
                                      multiSelect: multiSelect, host: "Studio", device: "iPhone",
                                      inFlight: inFlight)
    }

    func testOpenQuestionOnAnActDeviceIsInteractive() {
        XCTAssertEqual(resolve(.open(answerable: true)), .interactive)
    }

    func testWatchDeviceIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(.open(answerable: true), canAnswer: false), .answerOnHost(ReasonPhrases.answerOn(host: "Studio")))
    }

    func testQuestionNoDeviceMayAnswerIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(.open(answerable: false)), .answerOnHost(ReasonPhrases.answerOn(host: "Studio")))
    }

    func testUnknownQuestionStateIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(.unknown), .answerOnHost(ReasonPhrases.answerOn(host: "Studio")))
    }

    func testQuestionWithNoStateYetIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(nil), .answerOnHost(ReasonPhrases.answerOn(host: "Studio")))
    }

    func testMultiSelectQuestionIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(.open(answerable: true), multiSelect: true), .answerOnHost(ReasonPhrases.answerOn(host: "Studio")))
    }

    func testAnsweredQuestionNamesTheSurfaceAndTheChoice() {
        XCTAssertEqual(resolve(.answered(by: "Mac", choice: "Yes")), .answered("Answered on Mac: Yes"))
    }

    func testAnsweredQuestionIsShownAnsweredEvenForAWatchDevice() {
        XCTAssertEqual(resolve(.answered(by: "iPad", choice: "No"), canAnswer: false), .answered("Answered on iPad: No"))
    }

    func testClosedQuestionShowsNothingToTap() {
        XCTAssertEqual(resolve(.closed), .closed)
    }

    func testAnAnswerOfThisDeviceOnItsWayShowsSending() {
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.sending)), .sending)
    }

    func testTheHostsAnswerToThisDevicesAnswerIsShownAnswered() {
        XCTAssertEqual(resolve(.open(answerable: true),
                               progress: progress(.answered(by: "iPhone", choice: "Yes"))),
                       .answered("Answered on iPhone: Yes"))
        XCTAssertEqual(resolve(.open(answerable: true),
                               progress: progress(.answeredElsewhere(by: "Studio", choice: "No"))),
                       .answered("Answered on Studio: No"))
    }

    func testARefusedAnswerShowsTheReasonAndCanBeTappedAgain() {
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.failed(.rateLimited))),
                       .failed("Too many messages, wait a moment"))
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.failed(.notAccepted))),
                       .failed("Studio has not accepted this iPhone"))
    }

    func testAProgressThatIsNeitherAnAnswerNorAFailureLeavesTheCardInteractive() {
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.stopped)), .interactive)
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.notRunning)), .interactive)
    }

    // The new in-flight input

    func testAnAnswerInFlightShowsSendingEvenBeforeAnyProgressExists() {
        XCTAssertEqual(resolve(.open(answerable: true), progress: nil, inFlight: true), .sending)
    }

    func testAnAnswerInFlightShowsSendingNotTheEarlierFailure() {
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.failed(.rateLimited)), inFlight: true),
                       .sending)
    }

    func testAFailureShowsAsFailedWhenNothingIsInFlight() {
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.failed(.rateLimited)), inFlight: false),
                       .failed("Too many messages, wait a moment"))
    }

    func testAnAnswerInFlightWithProgressSendingShowsSending() {
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.sending), inFlight: true), .sending)
    }

    func testInFlightDoesNotChangeWhatTheCardShowsWhenThisDeviceMayNotAnswer() {
        XCTAssertEqual(resolve(.open(answerable: true), canAnswer: false, inFlight: true),
                       .answerOnHost(ReasonPhrases.answerOn(host: "Studio")))
        XCTAssertEqual(resolve(.open(answerable: true), multiSelect: true, inFlight: true),
                       .answerOnHost(ReasonPhrases.answerOn(host: "Studio")))
        XCTAssertEqual(resolve(.open(answerable: false), inFlight: true), .answerOnHost(ReasonPhrases.answerOn(host: "Studio")))
    }

    func testInFlightDoesNotHideTheHostsWordThatTheQuestionWasAnswered() {
        XCTAssertEqual(resolve(.answered(by: "Mac", choice: "Yes"), inFlight: true), .answered("Answered on Mac: Yes"))
        XCTAssertEqual(resolve(.closed, inFlight: true), .closed)
    }

    // The nit: no dangling colon

    func testAnAnsweredQuestionWithNoChoiceReadsAnsweredOnTheSurfaceWithNoColon() {
        XCTAssertEqual(resolve(.answered(by: "Mac", choice: nil)), .answered("Answered on Mac"))
        XCTAssertEqual(resolve(.answered(by: "Mac", choice: "")), .answered("Answered on Mac"))
    }

    func testAnAnswerProgressWithNoChoiceReadsAnsweredOnTheSurfaceWithNoColon() {
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.answered(by: "iPhone", choice: nil))),
                       .answered("Answered on iPhone"))
        XCTAssertEqual(resolve(.open(answerable: true), progress: progress(.answeredElsewhere(by: "Studio", choice: ""))),
                       .answered("Answered on Studio"))
    }

    func testAnAnsweredQuestionWithAChoiceKeepsTheColon() {
        XCTAssertEqual(resolve(.answered(by: "Mac", choice: "Yes")), .answered("Answered on Mac: Yes"))
    }

    // Recommended

    func testRecommendedOptionEndsWithRecommended() throws {
        XCTAssertTrue(HostedQuestionDisplay.isRecommended(try option("Use the cache (Recommended)")))
        XCTAssertTrue(HostedQuestionDisplay.isRecommended(try option("Use the cache (Recommended)  ")))
        XCTAssertTrue(HostedQuestionDisplay.isRecommended(try option("(Recommended)")))
    }

    func testOrdinaryOptionIsNotRecommended() throws {
        XCTAssertFalse(HostedQuestionDisplay.isRecommended(try option("Use the cache")))
        XCTAssertFalse(HostedQuestionDisplay.isRecommended(try option("(Recommended) Use the cache")))
        XCTAssertFalse(HostedQuestionDisplay.isRecommended(try option("")))
    }

    // Tappable

    func testOnlyAnInteractiveOrFailedCardCanBeTappedWhenTheSessionIsNotUnlocking() {
        XCTAssertTrue(HostedQuestionDisplay.tappable(.interactive, unlocking: false))
        XCTAssertTrue(HostedQuestionDisplay.tappable(.failed("Too many messages, wait a moment"), unlocking: false))
        XCTAssertFalse(HostedQuestionDisplay.tappable(.sending, unlocking: false))
        XCTAssertFalse(HostedQuestionDisplay.tappable(.answered("Answered on Mac: Yes"), unlocking: false))
        XCTAssertFalse(HostedQuestionDisplay.tappable(.answerOnHost(ReasonPhrases.answerOn(host: "Studio")), unlocking: false))
        XCTAssertFalse(HostedQuestionDisplay.tappable(.closed, unlocking: false))
    }

    func testNothingCanBeTappedWhileTheSessionIsUnlocking() {
        let displays: [HostedQuestionDisplay] = [
            .interactive, .sending, .answered("Answered on Mac: Yes"), .answerOnHost(ReasonPhrases.answerOn(host: "Studio")),
            .failed("Too many messages, wait a moment"), .closed,
        ]
        for display in displays {
            XCTAssertFalse(HostedQuestionDisplay.tappable(display, unlocking: true), "\(display)")
        }
    }

    // MARK: - Outgoing rows

    private func makeMessage(_ text: String, state: SendState, rig: ActRig) throws -> OutgoingMessage {
        let envelope = try rig.client.signSend(host: "studio", tag: "cody-1", text: text, signer: rig.ownSigner)
        return OutgoingMessage(id: envelope.actionId, text: text, tappedAt: rig.clock.now(), envelope: envelope,
                               state: state, transmitted: true, inDoubt: false)
    }

    private func turn(_ input: String, parts: [String] = [], from device: String? = "Ada's iPhone") -> DaemonTurn {
        DaemonTurn(id: "t-\(input)", userInput: input, timestamp: nil, blocks: [], isComplete: true,
                   userParts: parts,
                   sentFrom: device.map { SentFrom(deviceName: $0, deviceKind: .iphone) })
    }

    func testADeliveredMessageHidesOnceTheHostsTurnShowsItFromThisDevice() throws {
        let rig = ActRig()
        let message = try makeMessage("run the tests", state: .delivered, rig: rig)

        let rows = OutgoingRow.visible([message], turns: [turn("run the tests")], deviceName: "Ada's iPhone")

        XCTAssertTrue(rows.isEmpty)
    }

    func testADeliveredMessageHidesWhenTheTurnMergedItWithOthers() throws {
        let rig = ActRig()
        let message = try makeMessage("second message", state: .delivered, rig: rig)
        let merged = turn("first message\n\nsecond message", parts: ["first message", "second message"])

        XCTAssertTrue(OutgoingRow.visible([message], turns: [merged], deviceName: "Ada's iPhone").isEmpty)
    }

    func testADeliveredMessageStaysUntilTheTurnShowsIt() throws {
        let rig = ActRig()
        let message = try makeMessage("run the tests", state: .delivered, rig: rig)

        XCTAssertEqual(OutgoingRow.visible([message], turns: [], deviceName: "Ada's iPhone"), [message])
    }

    func testADeliveredMessageStaysWhenTheTurnWithItsTextWasSentFromAnotherDevice() throws {
        let rig = ActRig()
        let message = try makeMessage("run the tests", state: .delivered, rig: rig)

        XCTAssertEqual(OutgoingRow.visible([message], turns: [turn("run the tests", from: "Ada's iPad")],
                                           deviceName: "Ada's iPhone"), [message])
    }

    func testADeliveredMessageStaysWhenTheTurnWithItsTextWasTypedOnTheHost() throws {
        let rig = ActRig()
        let message = try makeMessage("run the tests", state: .delivered, rig: rig)

        XCTAssertEqual(OutgoingRow.visible([message], turns: [turn("run the tests", from: nil)],
                                           deviceName: "Ada's iPhone"), [message])
    }

    func testADeliveredMessageStaysWhenTheTurnFromThisDeviceHasOtherText() throws {
        let rig = ActRig()
        let message = try makeMessage("run the tests", state: .delivered, rig: rig)

        XCTAssertEqual(OutgoingRow.visible([message], turns: [turn("something else")], deviceName: "Ada's iPhone"),
                       [message])
    }

    func testAMessageThatIsNotDeliveredIsNeverHiddenByAMatchingTurn() throws {
        let rig = ActRig()
        let states: [SendState] = [.sending, .queued, .takenBack, .notSent(.rateLimited)]
        for state in states {
            let message = try makeMessage("run the tests", state: state, rig: rig)

            let rows = OutgoingRow.visible([message], turns: [turn("run the tests")], deviceName: "Ada's iPhone")

            XCTAssertEqual(rows, [message], "\(state)")
        }
    }

    func testAMayHaveReachedMessageIsHiddenOnceItsTurnShows() throws {
        let rig = ActRig()
        let message = try makeMessage("run the tests", state: .notSent(.mayHaveReached), rig: rig)

        XCTAssertEqual(OutgoingRow.visible([message], turns: [], deviceName: "Ada's iPhone"), [message])
        XCTAssertEqual(OutgoingRow.visible([message], turns: [turn("run the tests")], deviceName: "Ada's iPhone"), [])
    }

    func testVisibleKeepsTheOrderAndDropsOnlyTheDeliveredMessageThatIsShown() throws {
        let rig = ActRig()
        let first = try makeMessage("one", state: .sending, rig: rig)
        let shown = try makeMessage("two", state: .delivered, rig: rig)
        let third = try makeMessage("three", state: .delivered, rig: rig)
        let fourth = try makeMessage("four", state: .notSent(.rateLimited), rig: rig)

        let rows = OutgoingRow.visible([first, shown, third, fourth], turns: [turn("two")],
                                       deviceName: "Ada's iPhone")

        XCTAssertEqual(rows.map(\.text), ["one", "three", "four"])
    }

    func testVisibleOfNothingIsNothing() {
        XCTAssertTrue(OutgoingRow.visible([], turns: [turn("x")], deviceName: "Ada's iPhone").isEmpty)
    }

    func testAMessageThatIsNotNotSentOffersNoControls() throws {
        let rig = ActRig()
        let states: [SendState] = [.sending, .queued, .delivered, .takenBack]
        for state in states {
            let message = try makeMessage("go", state: state, rig: rig)

            XCTAssertEqual(OutgoingRow.controls(for: message, canRetry: true),
                           OutgoingRow.Controls(showsRetry: false, showsCopy: false, dismissNeedsConfirmation: false),
                           "\(state), even when canRetry says true")
            XCTAssertEqual(OutgoingRow.controls(for: message, canRetry: false),
                           OutgoingRow.Controls(showsRetry: false, showsCopy: false, dismissNeedsConfirmation: false),
                           "\(state)")
        }
    }

    func testANotSentMessageOffersRetryOnlyWhenKitSaysRetryWouldWork() throws {
        let rig = ActRig()
        let message = try makeMessage("go", state: .notSent(.rateLimited), rig: rig)

        XCTAssertTrue(OutgoingRow.controls(for: message, canRetry: true).showsRetry)
        XCTAssertFalse(OutgoingRow.controls(for: message, canRetry: false).showsRetry)
    }

    func testANotSentMessageAlwaysOffersCopy() throws {
        let rig = ActRig()
        let reasons: [NotSentReason] = [.noConnection, .hostUnreachable, .revoked, .notAccepted, .focusClosed,
                                        .rateLimited, .expired, .egressMetadata, .stoppedOnHost, .couldNotDeliver,
                                        .slashCommand, .mayHaveReached, .fileMention, .tooLong, .empty]
        for reason in reasons {
            let message = try makeMessage("go", state: .notSent(reason), rig: rig)
            XCTAssertTrue(OutgoingRow.controls(for: message, canRetry: true).showsCopy, "\(reason)")
            XCTAssertTrue(OutgoingRow.controls(for: message, canRetry: false).showsCopy, "\(reason)")
        }
    }

    func testDismissingNeedsConfirmationOnlyForAMessageThatMayHaveReachedTheHost() throws {
        let rig = ActRig()
        let reasons: [NotSentReason] = [.noConnection, .hostUnreachable, .revoked, .notAccepted, .focusClosed,
                                        .rateLimited, .expired, .egressMetadata, .stoppedOnHost, .couldNotDeliver,
                                        .slashCommand, .fileMention, .tooLong, .empty]
        for reason in reasons {
            let message = try makeMessage("go", state: .notSent(reason), rig: rig)
            XCTAssertFalse(OutgoingRow.controls(for: message, canRetry: true).dismissNeedsConfirmation, "\(reason)")
        }
        let maybe = try makeMessage("go", state: .notSent(.mayHaveReached), rig: rig)
        XCTAssertTrue(OutgoingRow.controls(for: maybe, canRetry: true).dismissNeedsConfirmation)
        XCTAssertTrue(OutgoingRow.controls(for: maybe, canRetry: false).dismissNeedsConfirmation)
    }

    func testAMayHaveReachedMessagePastTheWindowOffersCopyAndAConfirmedDismissButNoRetry() throws {
        let rig = ActRig()
        let message = try makeMessage("go", state: .notSent(.mayHaveReached), rig: rig)

        XCTAssertEqual(OutgoingRow.controls(for: message, canRetry: false),
                       OutgoingRow.Controls(showsRetry: false, showsCopy: true, dismissNeedsConfirmation: true))
    }

    // MARK: - Grant sheet model

    private func model(outcome: DeviceActStore.ConfirmOutcome? = nil, working: Bool = false,
                       hadExistingKey: Bool = false, newFingerprint: String? = nil) -> ActGrantSheetModel {
        ActGrantSheetModel(outcome: outcome, working: working, hadExistingKey: hadExistingKey,
                           newFingerprint: newFingerprint)
    }

    private let fingerprint = "4F2A 91C3 7B10 E5D2"

    func testBeforeAllowTheSheetIsAskingAndHidesEveryFingerprint() {
        let sheet = model(hadExistingKey: true, newFingerprint: fingerprint)

        XCTAssertEqual(sheet.phase, .beforeAllow)
        XCTAssertNil(sheet.fingerprintShown, "never an existing key's fingerprint before Allow")
        XCTAssertNil(sheet.statusText)
        XCTAssertTrue(sheet.allowEnabled)
        XCTAssertFalse(sheet.showsDone)
        XCTAssertTrue(sheet.showsNotNow)
    }

    func testBeforeAllowTheNoteSaysANewKeyWillReplaceTheExistingOne() {
        XCTAssertEqual(model(hadExistingKey: true).keyNote, ActGrantCopy.newKeyWillBeMade)
        XCTAssertEqual(ActGrantCopy.newKeyWillBeMade,
                       "A new key will be made when you allow, replacing the key this device has now. Its fingerprint appears here; check that it matches on your Mac.")
    }

    func testBeforeAllowTheNoteSaysTheFingerprintComesLaterWhenThereIsNoKey() {
        XCTAssertEqual(model(hadExistingKey: false).keyNote, ActGrantCopy.fingerprintLater)
    }

    func testWhileWorkingTheSheetIsWorkingAndOffersNeitherAllowNorAFingerprint() {
        let sheet = model(working: true, hadExistingKey: true, newFingerprint: fingerprint)

        XCTAssertEqual(sheet.phase, .working)
        XCTAssertNil(sheet.fingerprintShown)
        XCTAssertNil(sheet.keyNote)
        XCTAssertNil(sheet.statusText)
        XCTAssertFalse(sheet.allowEnabled)
        XCTAssertFalse(sheet.showsDone)
        XCTAssertTrue(sheet.showsNotNow)
    }

    func testWorkingBeatsAnEarlierOutcome() {
        XCTAssertEqual(model(outcome: .cancelled, working: true).phase, .working)
        XCTAssertEqual(model(outcome: .sent(keyId: "k"), working: true).phase, .working)
    }

    func testAfterTheConfirmationWentTheSheetShowsTheNewFingerprintAndWaitsForTheMac() {
        let sheet = model(outcome: .sent(keyId: "k"), hadExistingKey: true, newFingerprint: fingerprint)

        XCTAssertEqual(sheet.phase, .sent)
        XCTAssertEqual(sheet.fingerprintShown, fingerprint)
        XCTAssertNil(sheet.keyNote)
        XCTAssertEqual(sheet.statusText, ActGrantCopy.waitingForMac)
        XCTAssertFalse(sheet.allowEnabled)
        XCTAssertTrue(sheet.showsDone)
        XCTAssertFalse(sheet.showsNotNow)
    }

    func testTheSentSheetHasNoFingerprintToShowWhenTheStoreHasNone() {
        XCTAssertNil(model(outcome: .sent(keyId: "k"), newFingerprint: nil).fingerprintShown)
    }

    func testAFailedConfirmationShowsItsWordsAndNeverAFingerprint() {
        let failures: [(DeviceActStore.ConfirmOutcome, String)] = [
            (.cancelled, "Not confirmed."),
            (.expired, "This request has lapsed. Ask again on your Mac."),
            (.noOffer, "Could not confirm. Try again."),
            (.failed, "Could not confirm. Try again."),
        ]
        for (outcome, words) in failures {
            for existing in [true, false] {
                let sheet = model(outcome: outcome, hadExistingKey: existing, newFingerprint: fingerprint)

                XCTAssertEqual(sheet.phase, .failed(words), "\(outcome)")
                XCTAssertEqual(sheet.statusText, words, "\(outcome)")
                XCTAssertNil(sheet.fingerprintShown, "\(outcome)")
                XCTAssertEqual(sheet.keyNote, existing ? ActGrantCopy.newKeyWillBeMade : ActGrantCopy.fingerprintLater,
                               "\(outcome) existing=\(existing)")
                XCTAssertFalse(sheet.showsDone, "\(outcome)")
                XCTAssertTrue(sheet.showsNotNow, "\(outcome)")
            }
        }
    }

    func testAFailedConfirmationCanBeTriedAgainExceptWhenTheRequestLapsed() {
        XCTAssertTrue(model(outcome: .cancelled).allowEnabled)
        XCTAssertTrue(model(outcome: .noOffer).allowEnabled)
        XCTAssertTrue(model(outcome: .failed).allowEnabled)
        XCTAssertFalse(model(outcome: .expired).allowEnabled, "ask again on the Mac instead")
    }

    func testTheFailedPhaseCarriesTheGrantCopyOfTheOutcome() {
        for outcome: DeviceActStore.ConfirmOutcome in [.cancelled, .expired, .noOffer, .failed] {
            XCTAssertEqual(model(outcome: outcome).phase, .failed(ActGrantCopy.outcome(outcome) ?? ""), "\(outcome)")
        }
    }

    // MARK: - Grant sheet words

    func testGrantTitleNamesTheDevice() {
        XCTAssertEqual(ActGrantCopy.title(device: "iPhone"), "Allow this iPhone to send to sessions?")
    }

    func testGrantButtonsAndSentences() {
        XCTAssertEqual(ActGrantCopy.allow, "Allow")
        XCTAssertEqual(ActGrantCopy.notNow, "Not now")
        XCTAssertEqual(ActGrantCopy.withdraw, "Withdraw")
        XCTAssertEqual(ActGrantCopy.lapsedNow, "This request has lapsed. Ask again on your Mac.")
        XCTAssertEqual(ActGrantCopy.fingerprintLater,
                       "A new key is made on this device when you allow. Its fingerprint appears here; check that it matches on your Mac.")
        XCTAssertEqual(ActGrantCopy.waitingForMac,
                       "Waiting for your Mac to accept this key. Check that it shows the same fingerprint.")
        XCTAssertEqual(ActGrantCopy.cancelled, "Not confirmed.")
        XCTAssertEqual(ActGrantCopy.couldNotConfirm, "Could not confirm. Try again.")
    }

    func testCountdownReadsMinutesAndSeconds() {
        XCTAssertEqual(ActGrantCopy.countdown(125), "Expires in 2:05")
        XCTAssertEqual(ActGrantCopy.countdown(59), "Expires in 0:59")
        XCTAssertEqual(ActGrantCopy.countdown(60), "Expires in 1:00")
    }

    func testCountdownRoundsAPartialSecondUp() {
        XCTAssertEqual(ActGrantCopy.countdown(0.2), "Expires in 0:01")
    }

    func testCountdownIsNeverNegative() {
        XCTAssertEqual(ActGrantCopy.countdown(0), "Expires in 0:00")
        XCTAssertEqual(ActGrantCopy.countdown(-30), "Expires in 0:00")
    }

    func testTierLabels() {
        XCTAssertEqual(ActGrantCopy.tier(.act), "Act")
        XCTAssertEqual(ActGrantCopy.tier(.watch), "View")
    }

    func testAlertSentences() {
        XCTAssertEqual(ActGrantCopy.alert(.contested), ActCopy.grantContested)
        XCTAssertEqual(ActGrantCopy.alert(.lapsed), ActCopy.grantLapsed)
        XCTAssertEqual(ActGrantCopy.alert(.keyMismatch), ActCopy.anotherDeviceConfirmed)
    }

    func testOutcomeWordsForEveryConfirmResult() {
        XCTAssertEqual(ActGrantCopy.outcome(.sent(keyId: "k")), ActGrantCopy.waitingForMac)
        XCTAssertEqual(ActGrantCopy.outcome(.cancelled), "Not confirmed.")
        XCTAssertEqual(ActGrantCopy.outcome(.expired), "This request has lapsed. Ask again on your Mac.")
        XCTAssertEqual(ActGrantCopy.outcome(.noOffer), "Could not confirm. Try again.")
        XCTAssertEqual(ActGrantCopy.outcome(.failed), "Could not confirm. Try again.")
    }

    // MARK: - Key fingerprint

    func testFingerprintIsSixteenUpperCaseHexDigitsInFourGroupsOfFour() {
        let point = Data([0x04]) + Data(0..<64)
        XCTAssertEqual(point.count, 65)
        let shown = ActFingerprint.display(point)
        XCTAssertEqual(shown, "6BCD A99D 58E5 962B")
        XCTAssertEqual(shown.split(separator: " ").map(\.count), [4, 4, 4, 4])
    }
}
