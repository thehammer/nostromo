import XCTest
import NostromoKit

// Behavioural spec for the links the Slack tab builds and opens (job S1f).
//
// Open in Slack links are built from ids and the workspace domain the daemon reported, and every part is
// checked before it goes into a URL; a link inside a message comes from another person and may open only
// as http, https or mailto, never with whitespace or control characters in it. Pure: nothing is opened.

final class FredSlackLinksTests: XCTestCase {

    private let team = "T0SAMPLE"
    private let domain = "sample-workspace"
    private let conv = "C0GENERAL"
    private let parent = "1796914500.000100"
    private let reply = "1796914560.000100"

    // MARK: - Conversation

    func testAConversationOpensInTheSlackAppByTeamAndId() {
        XCTAssertEqual(FredSlackLinks.conversationURL(teamId: team, conversation: conv),
                       URL(string: "slack://channel?team=T0SAMPLE&id=C0GENERAL"))
    }

    func testAConversationLinkIsRefusedForAnIdThatIsNotAPlainId() {
        let bad = ["", "C0 GENERAL", "C0/GENERAL", "C0GENERAL&x=1", "C0GENERAL#", "Cé", "C0\nX", String(repeating: "C", count: 33)]
        for id in bad {
            XCTAssertNil(FredSlackLinks.conversationURL(teamId: team, conversation: id), "conversation '\(id)'")
            XCTAssertNil(FredSlackLinks.conversationURL(teamId: id, conversation: conv), "team '\(id)'")
        }
    }

    // MARK: - Messages

    func testAMessageLinksToItsArchivePageWithTheTimestampWithoutItsDot() {
        XCTAssertEqual(FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: parent),
                       URL(string: "https://sample-workspace.slack.com/archives/C0GENERAL/p1796914500000100"))
    }

    func testAThreadParentHasNoQueryEvenWhenItNamesItsOwnThread() {
        let expected = URL(string: "https://sample-workspace.slack.com/archives/C0GENERAL/p1796914500000100")
        XCTAssertEqual(FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: parent, threadTs: parent), expected)
        XCTAssertEqual(FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: parent, threadTs: nil), expected)
    }

    func testAReplyCarriesItsThreadSoSlackOpensTheThread() {
        XCTAssertEqual(FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: reply, threadTs: parent),
                       URL(string: "https://sample-workspace.slack.com/archives/C0GENERAL/p1796914560000100?thread_ts=1796914500.000100&cid=C0GENERAL"))
    }

    func testAThreadsOwnLinkIsItsParentMessage() {
        XCTAssertEqual(FredSlackLinks.threadURL(domain: domain, conversation: conv, threadTs: parent),
                       URL(string: "https://sample-workspace.slack.com/archives/C0GENERAL/p1796914500000100"))
    }

    func testABadDomainIsRefusedSoNoLinkCanPointAnywhereElse() {
        let bad = ["", "Sample", "sample.workspace", "evil.test/x#", "-sample", "sample-", "sample workspace",
                   "sample_workspace", "exämple", "sample\n", String(repeating: "a", count: 64)]
        for d in bad {
            XCTAssertNil(FredSlackLinks.messageURL(domain: d, conversation: conv, ts: parent), "domain '\(d)'")
            XCTAssertNil(FredSlackLinks.threadURL(domain: d, conversation: conv, threadTs: parent), "domain '\(d)'")
        }
    }

    func testABadConversationIdIsRefusedInAMessageLink() {
        for id in ["", "C0 X", "C0/X", "C0&x", String(repeating: "C", count: 33)] {
            XCTAssertNil(FredSlackLinks.messageURL(domain: domain, conversation: id, ts: parent), "'\(id)'")
        }
    }

    func testABadTimestampIsRefusedAsTheMessageOrAsTheThread() {
        let bad = ["", "1796914500", "1796914500.", ".000100", "17969.145.00", "abc.def", "1796914500.00010x",
                   "1796914500 .000100", "-1.0", "1796914500.000100/../x", String(repeating: "1", count: 21) + ".1"]
        for ts in bad {
            XCTAssertNil(FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: ts), "ts '\(ts)'")
            XCTAssertNil(FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: reply, threadTs: ts),
                         "thread_ts '\(ts)'")
            XCTAssertNil(FredSlackLinks.threadURL(domain: domain, conversation: conv, threadTs: ts), "thread '\(ts)'")
        }
    }

    // MARK: - What the Open in Slack buttons may hand to the system

    func testEveryLinkTheTabBuildsPassesTheDeepLinkCheck() throws {
        let urls = [
            FredSlackLinks.conversationURL(teamId: team, conversation: conv),
            FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: parent),
            FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: reply, threadTs: parent),
            FredSlackLinks.threadURL(domain: domain, conversation: conv, threadTs: parent),
        ]
        for url in urls {
            XCTAssertTrue(FredSlackLinks.isSlackDeepLink(try XCTUnwrap(url)), "\(String(describing: url))")
        }
    }

    func testOnlySlackDeepLinksPassTheDeepLinkCheck() {
        let notSlack = [
            "https://evil.test/archives/C0GENERAL/p1",
            "https://sample-workspace.slack.com.evil.test/archives/C0GENERAL/p1",
            "https://slack.com/archives/C0GENERAL/p1",
            "https://sample-workspace.slack.com/other/path",
            "http://sample-workspace.slack.com/archives/C0GENERAL/p1",
            "https://user@sample-workspace.slack.com/archives/C0GENERAL/p1",
            "https://user:pw@sample-workspace.slack.com/archives/C0GENERAL/p1",
            "https://sample-workspace.slack.com:8443/archives/C0GENERAL/p1",
            "https://Sample_Workspace.slack.com/archives/C0GENERAL/p1",
            "slack://open?team=T0SAMPLE",
            "slack://user@channel?team=T0SAMPLE&id=C0GENERAL",
            "javascript:alert(1)", "file:///etc/passwd", "mailto:pat@example.test", "ftp://example.test/archives/x",
        ]
        for text in notSlack {
            guard let url = URL(string: text) else { continue }
            XCTAssertFalse(FredSlackLinks.isSlackDeepLink(url), text)
        }
    }

    // MARK: - Open in Slack, checked against the workspace at open time

    private let sample = SlackWorkspace(name: "Sample Workspace", domain: "sample-workspace", teamId: "T0SAMPLE")

    func testEveryLinkBuiltForAWorkspaceIsOneOfThatWorkspacesOwn() throws {
        let urls = [
            FredSlackLinks.conversationURL(teamId: team, conversation: conv),
            FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: parent),
            FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: reply, threadTs: parent),
            FredSlackLinks.threadURL(domain: domain, conversation: conv, threadTs: parent),
        ]
        for url in urls {
            let url = try XCTUnwrap(url)
            XCTAssertTrue(FredSlackLinks.isSlackDeepLink(url, workspace: sample), url.absoluteString)
        }
    }

    func testAnotherWorkspacesLinkIsNotOpenedForThisOne() throws {
        let other = [
            "https://other-ws.slack.com/archives/C0GENERAL/p1",
            "https://other-ws.slack.com/archives/C0GENERAL/p1796914500000100?thread_ts=1796914500.000100&cid=C0GENERAL",
            "slack://channel?team=T0OTHER&id=C0GENERAL",
            "slack://channel?id=C0GENERAL",   // names no team at all
        ]
        for text in other {
            XCTAssertFalse(FredSlackLinks.isSlackDeepLink(try XCTUnwrap(URL(string: text)), workspace: sample), text)
        }
    }

    func testWithNoWorkspaceNoLinkIsOpened() throws {
        let urls = [
            FredSlackLinks.conversationURL(teamId: team, conversation: conv),
            FredSlackLinks.messageURL(domain: domain, conversation: conv, ts: parent),
        ]
        for url in urls {
            XCTAssertFalse(FredSlackLinks.isSlackDeepLink(try XCTUnwrap(url), workspace: nil))
        }
    }

    func testAnEnterpriseGridHostIsNotOpenedEvenForAWorkspaceThatNamesIt() throws {
        let grid = try XCTUnwrap(URL(string: "https://x.enterprise.slack.com/archives/C0GENERAL/p1796914500000100"))
        XCTAssertFalse(FredSlackLinks.isSlackDeepLink(grid, workspace: sample))
        let gridWorkspace = SlackWorkspace(name: "Grid", domain: "x.enterprise", teamId: "T0GRID")
        XCTAssertFalse(FredSlackLinks.isSlackDeepLink(grid, workspace: gridWorkspace))
        XCTAssertNil(FredSlackLinks.messageURL(domain: "x.enterprise", conversation: conv, ts: parent),
                     "no link is built for a domain with a dot in it")
    }

    func testALookAlikeHostIsNotOpenedForTheWorkspace() throws {
        let lookAlikes = [
            "https://sample-workspace.slack.com.evil.test/archives/C0GENERAL/p1",
            "https://evil.test/sample-workspace.slack.com/archives/C0GENERAL/p1",
            "https://sample-workspace.slack.com@evil.test/archives/C0GENERAL/p1",
            "https://user@sample-workspace.slack.com/archives/C0GENERAL/p1",
            "https://user:pw@sample-workspace.slack.com/archives/C0GENERAL/p1",
            "https://sample-workspace.slack.com:8443/archives/C0GENERAL/p1",
            "http://sample-workspace.slack.com/archives/C0GENERAL/p1",
            "https://sample-workspace.slack.com/not-archives/C0GENERAL/p1",
            "https://xsample-workspace.slack.com/archives/C0GENERAL/p1",
            "slack://channel@evil.test?team=T0SAMPLE&id=C0GENERAL",
            "slack://user@channel?team=T0SAMPLE&id=C0GENERAL",
        ]
        for text in lookAlikes {
            guard let url = URL(string: text) else { continue }
            XCTAssertFalse(FredSlackLinks.isSlackDeepLink(url, workspace: sample), text)
        }
    }

    // MARK: - Links inside a message

    func testOnlyHttpHttpsAndMailtoMayOpenFromAMessage() {
        for text in ["http://example.test/x", "https://example.test/x?q=1#f", "HTTPS://example.test/x", "mailto:pat@example.test"] {
            XCTAssertNotNil(FredSlackLinks.safeMessageURL(text), text)
        }
        for text in ["javascript:alert(1)", "file:///etc/passwd", "data:text/html,x", "slack://channel?team=T&id=C",
                     "ftp://example.test/x", "ssh://example.test", "x-apple.systempreferences:", "tel:5551234"] {
            XCTAssertNil(FredSlackLinks.safeMessageURL(text), text)
        }
    }

    func testAMessageLinkWithWhitespaceOrControlCharactersIsRefused() {
        for text in ["https://example.test/a b", " https://example.test", "https://example.test ", "https://example.test/a\tb",
                     "https://example.test/a\nb", "https://example.test/a\u{7}b", "https://example.test/\u{0}", "mailto:pat@exa mple.test"] {
            XCTAssertNil(FredSlackLinks.safeMessageURL(text), text.debugDescription)
        }
    }

    func testAWebLinkNeedsAHostAndNoEmbeddedCredentials() {
        for text in ["https:///nohost", "https://", "https://user@example.test/x", "https://user:pw@example.test/x"] {
            XCTAssertNil(FredSlackLinks.safeMessageURL(text), text)
        }
        XCTAssertNil(FredSlackLinks.safeMessageURL("mailto:"), "a mailto with no address")
        XCTAssertNil(FredSlackLinks.safeMessageURL(""))
        XCTAssertNil(FredSlackLinks.safeMessageURL("example.test/x"), "no scheme")
    }

    func testAnAbsurdlyLongMessageLinkIsRefused() {
        let long = "https://example.test/" + String(repeating: "a", count: FredSlackLinks.maxMessageLinkLength)
        XCTAssertNil(FredSlackLinks.safeMessageURL(long))
        XCTAssertNotNil(FredSlackLinks.safeMessageURL("https://example.test/" + String(repeating: "a", count: 200)))
    }

    func testTheSafeSchemesAreExactlyHttpHttpsAndMailto() {
        XCTAssertEqual(FredSlackLinks.messageSchemes, ["http", "https", "mailto"])
    }

    // MARK: - From real messages

    func testEveryMessageInTheGoldenFramesGetsAnOpenLinkAndRepliesCarryTheirThread() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let conversation = frames[0], thread = frames[1]

        for message in conversation.messages {
            let url = try XCTUnwrap(FredSlackLinks.messageURL(domain: domain, conversation: conversation.conversation,
                                                              ts: message.ts, threadTs: message.threadTs))
            XCTAssertTrue(FredSlackLinks.isSlackDeepLink(url))
            XCTAssertTrue(url.absoluteString.hasSuffix("p" + message.ts.replacingOccurrences(of: ".", with: "")),
                          "\(url): a message in the conversation, including a thread parent, has no query")
        }
        for message in thread.messages {
            let url = try XCTUnwrap(FredSlackLinks.messageURL(domain: domain, conversation: thread.conversation,
                                                              ts: message.ts, threadTs: message.threadTs))
            if message.ts == parent {
                XCTAssertNil(url.query, "the parent is opened as itself")
            } else {
                XCTAssertEqual(url.query, "thread_ts=1796914500.000100&cid=C0GENERAL", "\(message.ts)")
            }
        }
    }

    func testTheWorkspacesFromTheGoldenStateBuildTheConversationLink() throws {
        let state = try SlackTestFixtures.slackState("slack-state.json")
        let workspace = try XCTUnwrap(state.workspace)
        XCTAssertEqual(FredSlackConversationPresentation.openURL(workspace: workspace, conversation: conv, threadTs: nil),
                       URL(string: "slack://channel?team=T0SAMPLE&id=C0GENERAL"))
        XCTAssertEqual(FredSlackConversationPresentation.openURL(workspace: workspace, conversation: conv, threadTs: parent),
                       URL(string: "https://sample-workspace.slack.com/archives/C0GENERAL/p1796914500000100"))
        XCTAssertNil(FredSlackConversationPresentation.openURL(workspace: nil, conversation: conv, threadTs: nil),
                     "no workspace, no link")
    }
}
