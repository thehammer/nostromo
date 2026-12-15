// N1: the Deny-only confirm an approval notification's "Deny" action opens has NO Allow control.
// Two guards, because the rendered check depends on SwiftUI exposing its accessibility tree to a hosted run:
//   - the screen drawn in a real window with a live card (phase `.ready`) exposes no label that says Allow;
//   - the screen's own source never mentions Allow in code and never calls the chat's answer verb: the only
//     thing it can sign is a Deny, through the model's one button.

import XCTest
import SwiftUI
import Combine
import NostromoKit
@testable import Nostromo

@MainActor
private final class DenyStillTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let frames = PassthroughSubject<HostedServerMsg, Never>()
    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> {
        Just(ConnectionState.connecting).eraseToAnyPublisher()
    }
    func start() {}
    func stop() {}
    func send(_ msg: some Encodable) {}
}

@MainActor
private final class DenyNoticeSink: DenyNoticePoster {
    func post(_ notice: DenyNotice) {}
    func replaceDelivered(item: String, with notice: DenyNotice) {}
}

@MainActor
final class DenyConfirmViewTests: XCTestCase {

    private func spin(seconds: TimeInterval) async {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end { try? await Task.sleep(nanoseconds: 50_000_000) }
    }

    private func liveCard() throws -> ApprovalCardModel {
        let display = try JSONDecoder().decode(ApprovalDisplay.self, from: Data("""
        {"lines":[{"number":1,"kind":"command","cont":false,"segments":[{"text":"ls -la","kind":"plain"}]}],
         "command_count":1,"invisible_count":0,"non_ascii_count":0,"unparsed":false}
        """.utf8))
        let nowMs = UInt64(Date().timeIntervalSince1970 * 1000)
        let wire = ApprovalCardWire(cardId: "card-1", stallId: "stall-1", nonce: "AAECAwQFBgcICQoLDA0ODx",
                                    cardDigest: "digest", agentName: "cody", toolName: "Bash", displayName: "Bash",
                                    toolKind: "bash", display: display, cwd: "/tmp/work",
                                    createdAtMs: nowMs - 1_000, deadlineAtMs: nowMs + 900_000)
        return ApprovalCardModel(card: wire, gate: .open, host: "kobe")
    }

    /// Every accessibility label and value reachable from `root`, through views and accessibility containers.
    private func accessibilityText(from root: UIView) -> [String] {
        var out: [String] = []
        var seen = Set<ObjectIdentifier>()
        func visit(_ object: NSObject) {
            guard seen.insert(ObjectIdentifier(object)).inserted else { return }
            if let label = object.accessibilityLabel, !label.isEmpty { out.append(label) }
            if let value = object.accessibilityValue, !value.isEmpty { out.append(value) }
            for element in object.accessibilityElements ?? [] {
                if let next = element as? NSObject { visit(next) }
            }
            let count = object.accessibilityElementCount()
            if count != NSNotFound, count > 0 {
                for index in 0..<count {
                    if let next = object.accessibilityElement(at: index) as? NSObject { visit(next) }
                }
            }
            if let view = object as? UIView {
                for sub in view.subviews { visit(sub) }
            }
        }
        visit(root)
        return out
    }

    // MARK: - Rendered

    func testTheDenyConfirmWithALiveCardDrawsNoAllowControl() async throws {
        let transport = DenyStillTransport()
        let store = DaemonStore(client: transport)
        let actions = store.hostedChatActions(host: "kobe", tag: "cody-1")
        let payload = PushPayload(item: "approval-item-1", kind: .approval, host: "kobe")
        let model = DenyAllModel(payload: payload, deviceName: "Ada's iPhone", poster: DenyNoticeSink(),
                                 isConnected: { false })
        model.attach(backend: actions)
        model.offer(cards: [try liveCard()])
        XCTAssertEqual(model.phase, .ready, "the button is live")

        let host = UIHostingController(rootView: DenyConfirmContent(model: model, actions: actions, dismiss: {}))
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 390, height: 844))
        window.rootViewController = host
        window.makeKeyAndVisible()
        await spin(seconds: 0.6)
        defer { window.isHidden = true }

        XCTAssertNotNil(host.view, "the screen drew without trapping")
        let labels = accessibilityText(from: host.view)
        guard labels.contains(where: { $0.contains("Deny") }) else {
            throw XCTSkip("this run does not expose SwiftUI's accessibility tree; the source-level guard still ran")
        }
        let allow = labels.filter { $0.lowercased().contains("allow") }
        XCTAssertTrue(allow.isEmpty, "no Allow control or wording on the Deny-only screen: \(allow)")
    }

    // MARK: - Source

    /// The screen's source with comments removed (the file explains there is no Allow, in words).
    private func denyConfirmCode(from filePath: String = #filePath) throws -> String {
        var url = URL(fileURLWithPath: filePath)
        url.deleteLastPathComponent()   // iOS/NostromoTests
        url.deleteLastPathComponent()   // iOS
        url.appendPathComponent("Nostromo/Views/DenyConfirmView.swift")
        let source = try String(contentsOf: url, encoding: .utf8)
        return source.split(separator: "\n", omittingEmptySubsequences: false).map { line -> String in
            guard let range = line.range(of: "//") else { return String(line) }
            return String(line[line.startIndex..<range.lowerBound])
        }.joined(separator: "\n")
    }

    func testTheDenyConfirmSourceNeverMentionsAllowInCode() throws {
        let code = try denyConfirmCode()
        XCTAssertTrue(code.contains("DenyConfirmContent"), "the right file was read")
        XCTAssertFalse(code.lowercased().contains("allow"), "no Allow control, string or choice in the Deny screen")
    }

    func testTheDenyConfirmCanOnlySignThroughTheModelsOneButton() throws {
        let code = try denyConfirmCode()
        XCTAssertFalse(code.contains("answerApproval"), "the screen never calls the per-card answer verb")
        XCTAssertFalse(code.contains(".denyAll("), "the screen never signs by itself: only the model's confirm does")
        XCTAssertTrue(code.contains("model.confirm()"), "the one button goes through the model")
    }
}
