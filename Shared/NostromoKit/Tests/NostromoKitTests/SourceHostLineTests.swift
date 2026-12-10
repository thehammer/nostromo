// NostromoKit — SourceHostLineTests.swift
//
// "Send this screen" says whose content the picture shows. A screenshot taken in the app can show a
// session on one Mac and be sent into a session on another; the receiving agent cannot tell, so the
// message carries one plain line naming the other host(s). These are the pure rules; the send itself
// is `HostedChatActionsSourceHostLineTests`. What these guard:
//   * the line: none when the picture showed nothing, or only the destination's own host; otherwise
//     `This picture shows content from a.` / `a and b.` / `a, b and c.`, the names sorted, the
//     destination left out;
//   * a host name is sanitised like the approval card's: a line break or bidi control in it shows as a
//     visible token, so the line stays one line and reads left to right as written;
//   * only a picture captured from the app's own screen can carry it: a photo or a pasted picture
//     never does, even if it was given hosts, and its hosts never leak into a screenshot's line;
//   * the tray says "Will add: <line>";
//   * which hosts a set of visible screens reports (`ScreenCaptureEligibility.shownHosts`);
//   * `PreparedImage.withShownHosts` keeps the picture and makes it a different one for `==`;
//   * the assembled message text: typed text then the line on its own line; the line alone when nothing
//     is typed; "(image attached)" only when there is no line either; pictures-free text untouched.

import XCTest
@testable import NostromoKit

@MainActor
final class SourceHostLineTests: XCTestCase {

    private func line(_ hosts: Set<String>, to destination: String = "studio") -> String? {
        SourceHostLine.sourceLine(shownHosts: hosts, destination: destination)
    }

    private func screen(_ hosts: Set<String>, source: ImageSource = .appScreen, fill: UInt8 = 1) -> PreparedImage {
        ImageFixtures.prepared(bytes: 500, fill: fill, source: source).withShownHosts(hosts)
    }

    // MARK: - The line

    func testAPictureOfOnlyTheDestinationHostsOwnContentGetsNoLine() {
        XCTAssertNil(line(["studio"], to: "studio"))
    }

    func testAPictureThatShowedNoHostContentGetsNoLine() {
        XCTAssertNil(line([], to: "studio"))
    }

    func testOneOtherHostIsNamed() {
        XCTAssertEqual(line(["kobe"]), "This picture shows content from kobe.")
    }

    func testTwoOtherHostsAreNamedWithAnAnd() {
        XCTAssertEqual(line(["sendai", "kobe"]), "This picture shows content from kobe and sendai.")
    }

    func testThreeOtherHostsAreNamedWithCommasAndAnAndInSortedOrder() {
        XCTAssertEqual(line(["c", "a", "b"]), "This picture shows content from a, b and c.")
        XCTAssertEqual(line(["b", "c", "a"]), "This picture shows content from a, b and c.")
    }

    func testTheDestinationIsLeftOutOfTheNamesWhateverItsPlace() {
        XCTAssertEqual(line(["tokyo", "kobe", "sendai"], to: "tokyo"),
                       "This picture shows content from kobe and sendai.")
        XCTAssertEqual(line(["tokyo", "kobe"], to: "tokyo"), "This picture shows content from kobe.")
        XCTAssertEqual(line(["a", "b", "c"], to: "b"), "This picture shows content from a and c.")
    }

    func testTheSamePictureReadsDifferentlyForDifferentDestinations() {
        let shown: Set<String> = ["kobe", "studio"]

        XCTAssertEqual(line(shown, to: "studio"), "This picture shows content from kobe.")
        XCTAssertEqual(line(shown, to: "kobe"), "This picture shows content from studio.")
        XCTAssertEqual(line(shown, to: "sendai"), "This picture shows content from kobe and studio.")
    }

    func testTheLineIsOnePlainLineWithNoLineBreak() {
        for hosts: Set<String> in [["kobe"], ["a", "b"], ["a", "b", "c"]] {
            let text = line(hosts) ?? ""
            XCTAssertFalse(text.isEmpty, "\(hosts)")
            XCTAssertFalse(text.contains("\n"), "\(hosts)")
        }
    }

    // MARK: - An odd host name

    func testAHostNameWithALineBreakOrBidiControlsStaysOneLineAndIsShownAsTheApprovalCardShowsIt() throws {
        let odd = "ko\nbe\u{202E}x\u{2066}y"
        let sanitised = ApprovalDisplayModel.contextText(odd, keepingLineFeeds: false)
        XCTAssertNotEqual(sanitised, odd, "the premise: the sanitiser changes this name")

        let text = try XCTUnwrap(line([odd]))

        XCTAssertEqual(text, "This picture shows content from \(sanitised).")
        let hidden: Set<UInt32> = [0x0A, 0x0D, 0x2028, 0x2029, 0x85, 0x202A, 0x202B, 0x202C, 0x202D, 0x202E,
                                   0x2066, 0x2067, 0x2068, 0x2069, 0x200E, 0x200F, 0x061C]
        XCTAssertTrue(text.unicodeScalars.allSatisfy { !hidden.contains($0.value) },
                      "no raw line break or bidi control is left in the line")
        XCTAssertEqual(text.split(whereSeparator: \.isNewline).count, 1, "one line")
    }

    func testAnOddHostNameIsStillNamedAfterTheDestinationIsTakenOut() throws {
        let odd = "a\u{202E}b"

        let text = try XCTUnwrap(line([odd, "studio"], to: "studio"))

        XCTAssertEqual(text, "This picture shows content from \(ApprovalDisplayModel.contextText(odd, keepingLineFeeds: false)).")
        XCTAssertFalse(text.unicodeScalars.contains { $0.value == 0x202E })
    }

    // MARK: - Which pictures can carry it

    func testAScreenshotCarriesTheLine() {
        let pictures = [screen(["kobe"])]

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"),
                       "This picture shows content from kobe.")
    }

    func testAPhotoNeverCarriesTheLineEvenWhenItWasGivenHosts() {
        let pictures = [screen(["kobe"], source: .photo)]

        XCTAssertNil(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"))
    }

    func testAPastedPictureNeverCarriesTheLineEvenWhenItWasGivenHosts() {
        let pictures = [screen(["kobe"], source: .pasted)]

        XCTAssertNil(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"))
    }

    func testTwoScreenshotsShowTheUnionOfTheirHosts() {
        let pictures = [screen(["kobe"], fill: 1), screen(["sendai", "kobe"], fill: 2)]

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"),
                       "This picture shows content from kobe and sendai.")
    }

    func testAPhotosHostsDoNotLeakIntoAScreenshotsLine() {
        let pictures = [screen(["tokyo"], source: .photo, fill: 1), screen(["kobe"], source: .appScreen, fill: 2),
                        screen(["osaka"], source: .pasted, fill: 3)]

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"),
                       "This picture shows content from kobe.")
    }

    func testNoPicturesAndScreenshotsOfOnlyTheDestinationGetNoLine() {
        XCTAssertNil(SourceHostLine.sourceLine(pictures: [], destination: "studio"))
        XCTAssertNil(SourceHostLine.sourceLine(pictures: [screen(["studio"]), screen([], fill: 2)],
                                               destination: "studio"))
    }

    func testTheTrayTellsHimExactlyWhatWillBeAdded() {
        XCTAssertEqual(SourceHostLine.trayText("This picture shows content from kobe."),
                       "Will add: This picture shows content from kobe.")
    }

    // MARK: - The hosts a screen reports

    func testAChatReportsItsHost() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.chat(host: "kobe")]), ["kobe"])
    }

    func testAListReportsTheHostsItsRowsShow() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.list(hosts: ["kobe", "sendai"])]),
                       ["kobe", "sendai"])
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.list(hosts: [])]), [])
    }

    func testSettingsAPlainNoticeAndThePrimaryTabsReportNoHost() {
        for shown: VisibleScreen in [.settings, .other, .primaryTab(.perri), .primaryTab(.fred),
                                     .primaryTab(.teri)] {
            XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [shown]), [], "\(shown)")
        }
    }

    func testSeveralScreensReportTheirHostsTogether() {
        let screens: [VisibleScreen] = [.chat(host: "kobe"), .list(hosts: ["sendai", "kobe"]), .settings]

        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: screens), ["kobe", "sendai"])
    }

    func testNoScreensReportNoHost() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: []), [])
    }

    // MARK: - A picture that says which hosts it showed

    func testSayingWhichHostsAScreenShowedKeepsThePictureAndMakesItADifferentOneForEquality() {
        let plain = ImageFixtures.prepared(bytes: 800, fill: 5, source: .appScreen)
        XCTAssertEqual(plain.shownHosts, [])

        let said = plain.withShownHosts(["kobe"])

        XCTAssertEqual(said.shownHosts, ["kobe"])
        XCTAssertEqual(said.data, plain.data)
        XCTAssertEqual(said.id, plain.id, "the same picture in the tray")
        XCTAssertEqual(said.sha256, plain.sha256)
        XCTAssertEqual(said.source, .appScreen)
        XCTAssertEqual(plain.shownHosts, [], "the original is not changed")
        XCTAssertNotEqual(said, plain)
        XCTAssertNotEqual(said, plain.withShownHosts(["sendai"]))
        XCTAssertEqual(said, plain.withShownHosts(["kobe"]))
        XCTAssertEqual(said.withShownHosts([]), plain)
    }

    // MARK: - The assembled message text

    func testTypedTextThenTheLineOnItsOwnLine() {
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "look at this", hasPictures: true,
                                                      sourceLine: "This picture shows content from kobe."),
                       "look at this\nThis picture shows content from kobe.")
    }

    func testNothingTypedAndALineIsTheLineAlone() {
        for blank in ["", "   ", "\n \t\n"] {
            XCTAssertEqual(HostedChatActions.outgoingText(typed: blank, hasPictures: true,
                                                          sourceLine: "This picture shows content from kobe."),
                           "This picture shows content from kobe.", "\"\(blank)\"")
        }
    }

    func testNothingTypedAndNoLineIsTheImageOnlyText() {
        for blank in ["", "  ", "\n"] {
            XCTAssertEqual(HostedChatActions.outgoingText(typed: blank, hasPictures: true, sourceLine: nil),
                           ActCopy.imageOnlyText, "\"\(blank)\"")
        }
        XCTAssertEqual(ActCopy.imageOnlyText, "(image attached)")
    }

    func testTypedTextWithPicturesButNoLineIsUntouched() {
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "look at this", hasPictures: true, sourceLine: nil),
                       "look at this")
    }

    func testWithoutPicturesTheTextIsUntouchedEvenIfALineWerePassed() {
        let kobe = "This picture shows content from kobe."
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "hello", hasPictures: false, sourceLine: kobe), "hello")
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "", hasPictures: false, sourceLine: kobe), "")
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "  ", hasPictures: false, sourceLine: nil), "  ")
    }

    func testTheTypedTextIsKeptExactlyWithItsOwnLineBreaks() {
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "one\ntwo ", hasPictures: true, sourceLine: "L."),
                       "one\ntwo \nL.")
    }
}
