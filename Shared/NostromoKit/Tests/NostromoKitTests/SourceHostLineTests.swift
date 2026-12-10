// NostromoKit — SourceHostLineTests.swift
//
// "Send this screen" says whose content the picture shows. A screenshot taken in the app can show a
// session on one Mac and be sent into a session on another; the receiving agent cannot tell, so the
// message carries one plain line naming the other host(s). These are the pure rules; the send itself
// is `HostedChatActionsSourceHostLineTests`. What these guard:
//   * the line: none when the picture showed nothing, or only the destination's own host; otherwise
//     `The screenshot shows content from a.` (one screen picture) or `The screenshots show content from
//     a and b.` (two or more), the names sorted, `a, b and c`, the destination left out;
//   * hosts are reported by IDENTITY: the primary is named by its real host name when the phone knows a
//     valid one that is not also the destination's or a shown satellite's, else `the primary host`
//     (last); the app's display label "This Mac" is never in a line;
//   * a satellite name that is not a valid host name is left out; when that leaves nothing to name for a
//     capture that showed another host, the line says `another host`;
//   * only a picture captured from the app's own screen can carry it: a photo or a pasted picture
//     never does, even if it was given hosts, its hosts never leak into a screenshot's line, and it
//     does not make the line plural;
//   * the tray says "Will add: <line>";
//   * which hosts a set of visible screens reports (`ScreenCaptureEligibility.shownHosts`);
//   * `PreparedImage.withShownHosts` keeps the picture and makes it a different one for `==`;
//   * the assembled message text: typed text then the line on its own line; the line alone when nothing
//     is typed; "(image attached)" only when there is no line either; pictures-free text untouched.

import XCTest
@testable import NostromoKit

@MainActor
final class SourceHostLineTests: XCTestCase {

    private func sat(_ names: String...) -> Set<ShownHost> { Set(names.map(ShownHost.satellite)) }

    private func line(_ hosts: Set<ShownHost>, to destination: String = "studio", primaryName: String? = nil,
                      screenshots: Int = 1) -> String? {
        SourceHostLine.sourceLine(shownHosts: hosts, destination: destination, primaryName: primaryName,
                                  screenshots: screenshots)
    }

    private func screen(_ hosts: Set<ShownHost>, source: ImageSource = .appScreen, fill: UInt8 = 1) -> PreparedImage {
        ImageFixtures.prepared(bytes: 500, fill: fill, source: source).withShownHosts(hosts)
    }

    private func said(_ names: String) -> String { "The screenshot shows content from \(names)." }
    private func saidMany(_ names: String) -> String { "The screenshots show content from \(names)." }

    // MARK: - The line

    func testAPictureOfOnlyTheDestinationHostsOwnContentGetsNoLine() {
        XCTAssertNil(line(sat("studio"), to: "studio"))
    }

    func testAPictureThatShowedNoHostContentGetsNoLine() {
        XCTAssertNil(line([], to: "studio"))
    }

    func testOneOtherHostIsNamed() {
        XCTAssertEqual(line(sat("kobe")), "The screenshot shows content from kobe.")
    }

    func testTwoOtherHostsAreNamedWithAnAnd() {
        XCTAssertEqual(line(sat("sendai", "kobe")), said("kobe and sendai"))
    }

    func testThreeOtherHostsAreNamedWithCommasAndAnAndInSortedOrder() {
        XCTAssertEqual(line(sat("c", "a", "b")), said("a, b and c"))
        XCTAssertEqual(line(sat("b", "c", "a")), said("a, b and c"))
    }

    func testTheDestinationIsLeftOutOfTheNamesWhateverItsPlace() {
        XCTAssertEqual(line(sat("tokyo", "kobe", "sendai"), to: "tokyo"), said("kobe and sendai"))
        XCTAssertEqual(line(sat("tokyo", "kobe"), to: "tokyo"), said("kobe"))
        XCTAssertEqual(line(sat("a", "b", "c"), to: "b"), said("a and c"))
    }

    func testTheSamePictureReadsDifferentlyForDifferentDestinations() {
        let shown = sat("kobe", "studio")

        XCTAssertEqual(line(shown, to: "studio"), said("kobe"))
        XCTAssertEqual(line(shown, to: "kobe"), said("studio"))
        XCTAssertEqual(line(shown, to: "sendai"), said("kobe and studio"))
    }

    func testTheLineIsOnePlainLineWithNoLineBreak() {
        for hosts in [sat("kobe"), sat("a", "b"), sat("a", "b", "c"), sat("a", "b").union([.primary])] {
            let text = line(hosts) ?? ""
            XCTAssertFalse(text.isEmpty, "\(hosts)")
            XCTAssertFalse(text.contains("\n"), "\(hosts)")
        }
    }

    // MARK: - One screenshot or several

    func testOneScreenshotSaysTheScreenshotShowsAndSeveralSayTheScreenshotsShow() {
        XCTAssertEqual(line(sat("kobe"), screenshots: 1), "The screenshot shows content from kobe.")
        XCTAssertEqual(line(sat("kobe"), screenshots: 2), "The screenshots show content from kobe.")
        XCTAssertEqual(line(sat("kobe"), screenshots: 3), "The screenshots show content from kobe.")
        XCTAssertEqual(line(sat("kobe", "tokyo"), screenshots: 2), saidMany("kobe and tokyo"))
    }

    func testOneScreenshotAloneIsSingularAndTwoScreenshotsArePluralWhateverTheirHosts() {
        XCTAssertEqual(SourceHostLine.sourceLine(pictures: [screen(sat("kobe"), fill: 1)], destination: "studio"),
                       said("kobe"))
        XCTAssertEqual(SourceHostLine.sourceLine(pictures: [screen(sat("kobe"), fill: 1),
                                                            screen(sat("kobe"), fill: 2)], destination: "studio"),
                       saidMany("kobe"), "two screenshots of the same host are still two screenshots")
        XCTAssertEqual(SourceHostLine.sourceLine(pictures: [screen(sat("kobe"), fill: 1),
                                                            screen([], fill: 2)], destination: "studio"),
                       saidMany("kobe"), "the second screenshot showed no host but is still a screenshot")
    }

    func testAPhotosPictureBesideOneScreenshotDoesNotMakeTheLinePlural() {
        let photo = screen(sat("tokyo"), source: .photo, fill: 1)
        let pasted = screen([], source: .pasted, fill: 2)
        let shot = screen(sat("kobe"), fill: 3)

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: [photo, shot], destination: "studio"), said("kobe"))
        XCTAssertEqual(SourceHostLine.sourceLine(pictures: [shot, photo, pasted], destination: "studio"),
                       said("kobe"))
    }

    // MARK: - The primary host, by identity

    func testTheSessionsListInAllScopeSentToASatelliteNamesThePrimaryByItsRealNameWhenKnown() {
        let allScope = ScreenCaptureEligibility.shownHosts(of: [.list(hosts: ["kobe"], includesPrimary: true)])

        XCTAssertEqual(line(allScope, to: "kobe", primaryName: "sendai"), said("sendai"),
                       "to kobe: the primary only, by its real name")
        XCTAssertEqual(line(allScope, to: "studio", primaryName: "sendai"), said("kobe and sendai"))
    }

    func testThePrimaryIsCalledThePrimaryHostWhenItsNameIsNotKnown() {
        let allScope = ScreenCaptureEligibility.shownHosts(of: [.list(hosts: ["kobe"], includesPrimary: true)])

        XCTAssertEqual(line(allScope, to: "kobe", primaryName: nil), said("the primary host"))
        XCTAssertEqual(line(allScope, to: "kobe"), said("the primary host"), "no name given at all")
        XCTAssertEqual(line(allScope, to: "studio", primaryName: nil), said("kobe and the primary host"))
    }

    func testOnlyThePrimaryShownIsNamedByItsRealNameOrThePhrase() {
        XCTAssertEqual(line([.primary], primaryName: "sendai"), said("sendai"))
        XCTAssertEqual(line([.primary], primaryName: nil), said("the primary host"))
        XCTAssertEqual(line([.primary], primaryName: "sendai", screenshots: 2), saidMany("sendai"))
    }

    func testThePrimarysRealNameIsSortedAmongTheSatellitesNames() {
        XCTAssertEqual(line(sat("kobe", "tokyo").union([.primary]), primaryName: "osaka"),
                       said("kobe, osaka and tokyo"))
        XCTAssertEqual(line(sat("kobe", "tokyo").union([.primary]), primaryName: "aomori"),
                       said("aomori, kobe and tokyo"))
        XCTAssertEqual(line(sat("kobe", "tokyo").union([.primary]), primaryName: "zushi"),
                       said("kobe, tokyo and zushi"))
    }

    func testThePrimaryHostPhraseGoesLastAfterTheSortedSatelliteNamesWhateverTheyAre() {
        XCTAssertEqual(line(sat("zed", "kobe").union([.primary])), said("kobe, zed and the primary host"))
        XCTAssertEqual(line(sat("aaa").union([.primary])), said("aaa and the primary host"))
        XCTAssertEqual(line(sat("zed").union([.primary]), primaryName: "This Mac"), said("zed and the primary host"),
                       "an unusable name falls back to the phrase, still last")
    }

    func testThePrimarysNameThatIsNotAValidHostNameIsReplacedByThePhrase() {
        let invalid = ["This Mac", "Sendai", "", " ", "has space", "9lives", "-lead", "under_score", "kobé",
                       "a\nb", "ab\u{202E}c", String(repeating: "a", count: 17)]
        for name in invalid {
            XCTAssertEqual(line([.primary], primaryName: name), said("the primary host"), "\"\(name)\"")
        }
    }

    func testThePrimarysNameAtTheLimitOfAValidHostNameIsUsed() {
        let longest = "a" + String(repeating: "b", count: 15)
        XCTAssertEqual(longest.utf8.count, 16)

        XCTAssertEqual(line([.primary], primaryName: longest), said(longest))
        XCTAssertEqual(line([.primary], primaryName: "a-1"), said("a-1"))
    }

    func testThePrimarysNameThatIsTheDestinationsNameIsReplacedByThePhrase() {
        XCTAssertEqual(line([.primary], to: "studio", primaryName: "studio"), said("the primary host"),
                       "the primary is not the destination: naming it 'studio' would read as the destination's own")
        XCTAssertEqual(line(sat("kobe").union([.primary]), to: "studio", primaryName: "studio"),
                       said("kobe and the primary host"))
    }

    func testThePrimaryIsNeverTheDestinationSoASatelliteWithThePrimarysNameIsStillToldApart() {
        XCTAssertNil(line(sat("studio"), to: "studio", primaryName: "studio"),
                     "the destination's own content: no line")
        XCTAssertEqual(line(sat("studio").union([.primary]), to: "studio", primaryName: "studio"),
                       said("the primary host"),
                       "the satellite is left out by identity; the primary is still another host")
    }

    func testThePrimarysNameThatIsAShownSatellitesNameIsReplacedByThePhraseForThePrimary() {
        XCTAssertEqual(line(sat("kobe").union([.primary]), primaryName: "kobe"), said("kobe and the primary host"),
                       "two different hosts must not read as one")
        XCTAssertEqual(line(sat("kobe", "tokyo").union([.primary]), primaryName: "tokyo"),
                       said("kobe, tokyo and the primary host"))
    }

    // MARK: - A satellite name that is not a valid host name

    func testASatelliteNameThatIsNotAValidHostNameIsLeftOutAndTheLineSaysAnotherHost() {
        for name in ["Kobe", "This Mac", "", "has space", "9lives", "kobé", String(repeating: "a", count: 17)] {
            XCTAssertEqual(line(sat(name)), said("another host"), "\"\(name)\"")
        }
    }

    func testAnInvalidNameAmongValidOnesIsDroppedSilently() {
        XCTAssertEqual(line(sat("kobe", "Bad Name", "tokyo")), said("kobe and tokyo"))
        XCTAssertEqual(line(sat("kobe", "This Mac")), said("kobe"))
        XCTAssertEqual(line(sat("kobe", "ko\nbe")), said("kobe"))
    }

    func testOnlyInvalidNamesSayAnotherHostOnceNotOnePerName() {
        XCTAssertEqual(line(sat("Bad One", "Bad Two")), said("another host"))
        XCTAssertEqual(line(sat("Bad One", "Bad Two"), screenshots: 2), saidMany("another host"))
    }

    func testAnInvalidSatelliteNextToTheDestinationStillSaysAnotherHost() {
        XCTAssertEqual(line(sat("studio", "Bad Name"), to: "studio"), said("another host"),
                       "something other than the destination was shown")
    }

    func testAnInvalidSatelliteBesideThePrimaryLeavesThePrimaryAsTheOnlyNamedHost() {
        XCTAssertEqual(line(sat("Bad Name").union([.primary]), primaryName: "sendai"), said("sendai"))
        XCTAssertEqual(line(sat("Bad Name").union([.primary])), said("the primary host"),
                       "the primary was named by the phrase, so there is no need for 'another host'")
    }

    func testAHostNameWithALineBreakOrBidiControlsNeverReachesTheLineAndTheLineStaysOneLine() throws {
        let odd = "ko\nbe\u{202E}x\u{2066}y"

        let text = try XCTUnwrap(line(sat(odd, "tokyo")))
        let primaryOdd = try XCTUnwrap(line([.primary], primaryName: odd))

        for shown in [text, primaryOdd] {
            let hidden: Set<UInt32> = [0x0A, 0x0D, 0x2028, 0x2029, 0x85, 0x202A, 0x202B, 0x202C, 0x202D, 0x202E,
                                       0x2066, 0x2067, 0x2068, 0x2069, 0x200E, 0x200F, 0x061C]
            XCTAssertTrue(shown.unicodeScalars.allSatisfy { !hidden.contains($0.value) },
                          "no raw line break or bidi control is left in the line: \(shown)")
            XCTAssertEqual(shown.split(whereSeparator: \.isNewline).count, 1, "one line")
        }
        XCTAssertEqual(text, said("tokyo"))
        XCTAssertEqual(primaryOdd, said("the primary host"))
    }

    // MARK: - The app's label for the primary

    func testThePrimaryIsNeverReportedUnderItsDisplayLabel() {
        // The app's word for the primary is "This Mac"; to an agent on another host that reads as that
        // host's own Mac. A screen that passed it as a satellite's name is dropped by the name rule;
        // given as the primary's name it is replaced by the phrase.
        XCTAssertEqual(line(sat("This Mac")), said("another host"))
        XCTAssertEqual(line(sat("This Mac", "kobe")), said("kobe"))
        XCTAssertEqual(line(sat("This Mac").union([.primary])), said("the primary host"))
        XCTAssertEqual(line([.primary], primaryName: "This Mac"), said("the primary host"))

        let everyShape: [Set<ShownHost>] = [[.primary], sat("This Mac"), sat("This Mac", "kobe"),
                                            sat("This Mac", "kobe").union([.primary]), [.primary, .satellite("tokyo")]]
        for shown in everyShape {
            for name: String? in [nil, "This Mac", "sendai"] {
                for count in [1, 2] {
                    let text = line(shown, to: "studio", primaryName: name, screenshots: count) ?? ""
                    XCTAssertFalse(text.contains("This Mac"), "\(shown) \(String(describing: name)): \(text)")
                    XCTAssertFalse(text.lowercased().contains("this mac"), text)
                }
            }
        }
    }

    func testAListThatShowsThePrimaryReportsThePrimaryNotALabel() {
        let shown = ScreenCaptureEligibility.shownHosts(of: [.list(hosts: [], includesPrimary: true)])

        XCTAssertEqual(shown, [.primary])
        XCTAssertFalse(shown.contains(.satellite("This Mac")))
    }

    // MARK: - Which pictures can carry it

    func testAScreenshotCarriesTheLine() {
        let pictures = [screen(sat("kobe"))]

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"),
                       "The screenshot shows content from kobe.")
    }

    func testAScreenshotOfThePrimaryCarriesTheLineWithThePrimarysNameWhenGiven() {
        let pictures = [screen([.primary])]

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio", primaryName: "sendai"),
                       said("sendai"))
        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"),
                       said("the primary host"))
    }

    func testAPhotoNeverCarriesTheLineEvenWhenItWasGivenHosts() {
        let pictures = [screen(sat("kobe").union([.primary]), source: .photo)]

        XCTAssertNil(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"))
    }

    func testAPastedPictureNeverCarriesTheLineEvenWhenItWasGivenHosts() {
        let pictures = [screen(sat("kobe"), source: .pasted)]

        XCTAssertNil(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"))
    }

    func testTwoScreenshotsShowTheUnionOfTheirHosts() {
        let pictures = [screen(sat("kobe"), fill: 1), screen(sat("sendai", "kobe"), fill: 2)]

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"),
                       saidMany("kobe and sendai"))
    }

    func testTwoScreenshotsOneOfThePrimaryAndOneOfASatelliteNameBothAndAreSaidInThePlural() {
        let pictures = [screen([.primary], fill: 1), screen(sat("kobe"), fill: 2)]

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio", primaryName: "sendai"),
                       saidMany("kobe and sendai"))
        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio"),
                       saidMany("kobe and the primary host"))
    }

    func testAPhotosHostsDoNotLeakIntoAScreenshotsLine() {
        let pictures = [screen(sat("tokyo"), source: .photo, fill: 1), screen(sat("kobe"), source: .appScreen, fill: 2),
                        screen(sat("osaka").union([.primary]), source: .pasted, fill: 3)]

        XCTAssertEqual(SourceHostLine.sourceLine(pictures: pictures, destination: "studio", primaryName: "sendai"),
                       said("kobe"))
    }

    func testNoPicturesAndScreenshotsOfOnlyTheDestinationGetNoLine() {
        XCTAssertNil(SourceHostLine.sourceLine(pictures: [], destination: "studio"))
        XCTAssertNil(SourceHostLine.sourceLine(pictures: [screen(sat("studio")), screen([], fill: 2)],
                                               destination: "studio"))
    }

    func testOnlyPhotosAndPastedPicturesGetNoLineEvenIfTheyWereGivenHosts() {
        XCTAssertNil(SourceHostLine.sourceLine(pictures: [screen(sat("kobe"), source: .photo, fill: 1),
                                                          screen(sat("tokyo"), source: .pasted, fill: 2)],
                                               destination: "studio"))
    }

    func testTheTrayTellsHimExactlyWhatWillBeAdded() {
        XCTAssertEqual(SourceHostLine.trayText("The screenshot shows content from kobe."),
                       "Will add: The screenshot shows content from kobe.")
        XCTAssertEqual(SourceHostLine.trayText(said("kobe and the primary host")),
                       "Will add: The screenshot shows content from kobe and the primary host.")
    }

    // MARK: - The hosts a screen reports

    func testAChatReportsItsHost() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.chat(host: "kobe")]), sat("kobe"))
    }

    func testAListReportsTheHostsItsRowsShow() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.list(hosts: ["kobe", "sendai"])]),
                       sat("kobe", "sendai"))
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.list(hosts: [])]), [])
    }

    func testAListThatShowsOnlyThePrimaryReportsThePrimary() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.list(hosts: [], includesPrimary: true)]), [.primary])
    }

    func testAListThatShowsThePrimaryAndSatellitesReportsBoth() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.list(hosts: ["kobe"], includesPrimary: true)]),
                       sat("kobe").union([.primary]))
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [.list(hosts: ["kobe"], includesPrimary: false)]),
                       sat("kobe"))
    }

    func testPerrisQueueReportsThePrimaryOnlyWhenItHasContentOnScreenAlongsideSatelliteRows() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(
            of: [.perri(satellites: ["kobe"], primaryHasContent: true)]), sat("kobe").union([.primary]))
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(
            of: [.perri(satellites: ["kobe"], primaryHasContent: false)]), sat("kobe"))
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(
            of: [.perri(satellites: [], primaryHasContent: true)]), [],
            "the primary's own Perri tab is a tab, which reports no host")
    }

    func testSettingsAPlainNoticeAndThePrimaryTabsReportNoHost() {
        for shown: VisibleScreen in [.settings, .other, .primaryTab(.perri), .primaryTab(.fred),
                                     .primaryTab(.teri)] {
            XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: [shown]), [], "\(shown)")
        }
    }

    func testSeveralScreensReportTheirHostsTogether() {
        let screens: [VisibleScreen] = [.chat(host: "kobe"), .list(hosts: ["sendai", "kobe"], includesPrimary: true),
                                        .settings]

        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: screens), sat("kobe", "sendai").union([.primary]))
    }

    func testNoScreensReportNoHost() {
        XCTAssertEqual(ScreenCaptureEligibility.shownHosts(of: []), [])
    }

    // MARK: - A picture that says which hosts it showed

    func testSayingWhichHostsAScreenShowedKeepsThePictureAndMakesItADifferentOneForEquality() {
        let plain = ImageFixtures.prepared(bytes: 800, fill: 5, source: .appScreen)
        XCTAssertEqual(plain.shownHosts, [])

        let withHosts = plain.withShownHosts(sat("kobe"))

        XCTAssertEqual(withHosts.shownHosts, sat("kobe"))
        XCTAssertEqual(withHosts.data, plain.data)
        XCTAssertEqual(withHosts.id, plain.id, "the same picture in the tray")
        XCTAssertEqual(withHosts.sha256, plain.sha256)
        XCTAssertEqual(withHosts.source, .appScreen)
        XCTAssertEqual(plain.shownHosts, [], "the original is not changed")
        XCTAssertNotEqual(withHosts, plain)
        XCTAssertNotEqual(withHosts, plain.withShownHosts(sat("sendai")))
        XCTAssertEqual(withHosts, plain.withShownHosts(sat("kobe")))
        XCTAssertEqual(withHosts.withShownHosts([]), plain)
        XCTAssertNotEqual(plain.withShownHosts([.primary]), plain.withShownHosts(sat("kobe")),
                          "the primary is not a satellite")
    }

    // MARK: - The assembled message text

    func testTypedTextThenTheLineOnItsOwnLine() {
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "look at this", hasPictures: true,
                                                      sourceLine: "The screenshot shows content from kobe."),
                       "look at this\nThe screenshot shows content from kobe.")
    }

    func testNothingTypedAndALineIsTheLineAlone() {
        for blank in ["", "   ", "\n \t\n"] {
            XCTAssertEqual(HostedChatActions.outgoingText(typed: blank, hasPictures: true,
                                                          sourceLine: "The screenshot shows content from kobe."),
                           "The screenshot shows content from kobe.", "\"\(blank)\"")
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
        let kobe = "The screenshot shows content from kobe."
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "hello", hasPictures: false, sourceLine: kobe), "hello")
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "", hasPictures: false, sourceLine: kobe), "")
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "  ", hasPictures: false, sourceLine: nil), "  ")
    }

    func testTheTypedTextIsKeptExactlyWithItsOwnLineBreaks() {
        XCTAssertEqual(HostedChatActions.outgoingText(typed: "one\ntwo ", hasPictures: true, sourceLine: "L."),
                       "one\ntwo \nL.")
    }
}
