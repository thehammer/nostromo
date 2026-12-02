// The pure view-model helpers of the iOS Act tier: the composer's rules and notices, the hosted
// question card's display, and the grant sheet's words. They decide what the operator reads and
// whether Send may be tapped; none of them touches the network or the Secure Enclave.
//
// Not covered here (the Kit gives the iOS test target no way to build them): `OutgoingMessage`
// and `ControlProgress` have only internal initialisers, so `OutgoingMessageRow.visible` and the
// question card's sending / failed / answeredElsewhere progress cases are left to Kit-level tests.

import XCTest
import NostromoKit
@testable import Nostromo

final class ActViewModelTests: XCTestCase {

    // MARK: - Composer: counter

    func testCounterIsHiddenBelowSevenThousandScalars() {
        XCTAssertNil(ComposerRules.counterText(for: String(repeating: "a", count: 6_999)))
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

    // MARK: - Composer: notice

    private func notice(_ availability: SendAvailability, reason: String? = nil, mismatch: Bool = false) -> String? {
        ComposerNotice.text(for: availability, deviceName: "iPhone", host: "Studio",
                            actDisabledReason: reason, mismatch: mismatch)
    }

    func testNoNoticeWhenTheDeviceMaySend() {
        XCTAssertNil(notice(.ok))
    }

    func testNoNoticeForAWatchDevice() {
        XCTAssertNil(notice(.watch))
    }

    func testNoticeSaysTheHostHasNotAcceptedThisDevice() {
        XCTAssertEqual(notice(.notAccepted(host: "Studio")), "Studio has not accepted this iPhone")
    }

    func testNoticeSaysTheFocusNoLongerAcceptsMessages() {
        XCTAssertEqual(notice(.focusClosed), "This focus no longer accepts messages from devices")
    }

    func testNoticeForAnotherDeviceHavingConfirmedTheGrant() {
        XCTAssertEqual(notice(.noAct, mismatch: true), ActCopy.anotherDeviceConfirmed)
        XCTAssertEqual(ActCopy.anotherDeviceConfirmed, "Another device confirmed this grant")
    }

    func testNoticeForNoActUsesTheStoresReasonWhenThereIsOne() {
        XCTAssertEqual(notice(.noAct, reason: "Face ID is off"), "Face ID is off")
    }

    func testNoticeForNoActWithNoReasonSaysNoConnection() {
        XCTAssertEqual(notice(.noAct), ActCopy.noConnection)
    }

    func testMismatchBeatsTheReasonForNoAct() {
        XCTAssertEqual(notice(.noAct, reason: "Face ID is off", mismatch: true), ActCopy.anotherDeviceConfirmed)
    }

    func testNoticeWhenWhatIsShownIsNotCurrentSaysNoConnection() {
        XCTAssertEqual(notice(.notCurrent), ActCopy.noConnection)
    }

    // MARK: - Hosted question card

    private func option(_ label: String, description: String = "") throws -> DaemonAskOption {
        let json = try JSONSerialization.data(withJSONObject: ["label": label, "description": description])
        return try JSONDecoder().decode(DaemonAskOption.self, from: json)
    }

    private func resolve(_ state: QuestionState?, canAnswer: Bool = true,
                         multiSelect: Bool = false) -> HostedQuestionDisplay {
        HostedQuestionDisplay.resolve(state: state, progress: nil, canAnswer: canAnswer,
                                      multiSelect: multiSelect, host: "Studio", device: "iPhone")
    }

    func testOpenQuestionOnAnActDeviceIsInteractive() {
        XCTAssertEqual(resolve(.open(answerable: true)), .interactive)
    }

    func testWatchDeviceIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(.open(answerable: true), canAnswer: false), .answerOnHost("Answer it on Studio"))
    }

    func testQuestionNoDeviceMayAnswerIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(.open(answerable: false)), .answerOnHost("Answer it on Studio"))
    }

    func testUnknownQuestionStateIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(.unknown), .answerOnHost("Answer it on Studio"))
    }

    func testQuestionWithNoStateYetIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(nil), .answerOnHost("Answer it on Studio"))
    }

    func testMultiSelectQuestionIsToldToAnswerOnTheHost() {
        XCTAssertEqual(resolve(.open(answerable: true), multiSelect: true), .answerOnHost("Answer it on Studio"))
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

    func testRecommendedOptionEndsWithRecommended() throws {
        XCTAssertTrue(HostedQuestionDisplay.isRecommended(try option("Use the cache (Recommended)")))
        XCTAssertTrue(HostedQuestionDisplay.isRecommended(try option("Use the cache (Recommended)  ")))
    }

    func testOrdinaryOptionIsNotRecommended() throws {
        XCTAssertFalse(HostedQuestionDisplay.isRecommended(try option("Use the cache")))
        XCTAssertFalse(HostedQuestionDisplay.isRecommended(try option("(Recommended) Use the cache")))
    }

    // MARK: - Grant sheet words

    func testGrantTitleNamesTheDevice() {
        XCTAssertEqual(ActGrantCopy.title(device: "iPhone"), "Allow this iPhone to send to sessions?")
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
        XCTAssertEqual(ActGrantCopy.tier(.watch), "Watch")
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
