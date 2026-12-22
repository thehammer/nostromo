// L5: the Waiting on you section and banner drawn in a real window with the environment the app gives them (a view that reads an environment object nobody injected traps at draw time).
// "Waiting on you" in the real app: the banner on the other tabs shows only while something waits, and
// the section that heads the Queue tab's list draws every kind of item (and an ended one) in a real
// `List` with the environment the app gives it. SwiftUI traps at draw time when a view reads an
// environment object nobody injected, which a pure Kit test cannot see; a hosted run in a real window can.

import XCTest
import SwiftUI
import Combine
import NostromoKit
@testable import Nostromo

@MainActor
private final class QuietTransport: DaemonTransport {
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
final class WaitingOnYouTests: XCTestCase {

    private func spin(seconds: TimeInterval) async {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end { try? await Task.sleep(nanoseconds: 50_000_000) }
    }

    private func fittingHeight<V: View>(of view: V) -> CGFloat {
        UIHostingController(rootView: view).sizeThatFits(in: CGSize(width: 390, height: 800)).height
    }

    // MARK: - The banner

    func testTheBannerWordsAreTheListsBannerWords() {
        XCTAssertNil(WaitingList.bannerText(count: 0))
        XCTAssertEqual(WaitingList.bannerText(count: 1), "1 waiting on you")
        XCTAssertEqual(WaitingList.bannerText(count: 2), "2 waiting on you")
    }

    func testTheBannerTakesNoRoomWhileNothingWaits() {
        XCTAssertEqual(fittingHeight(of: WaitingBanner(count: 0, destinationName: "Queue", show: {})), 0, accuracy: 0.5)
    }

    func testTheBannerTakesRoomWhileSomethingWaits() {
        XCTAssertGreaterThan(fittingHeight(of: WaitingBanner(count: 1, destinationName: "Queue", show: {})), 10)
        XCTAssertGreaterThan(fittingHeight(of: WaitingBanner(count: 2, destinationName: "Queue", show: {})), 10)
    }

    // MARK: - The section

    func testTheSectionDrawsEveryKindOfItemAndAnEndedOneInsideAListWithoutTrapping() async throws {
        let transport = QuietTransport()
        let push = PushModel(transport: transport)
        let store = DaemonStore(client: transport)
        let session = AppSession(credentials: InMemoryDeviceCredentialStore())

        func send(_ items: [PushWaitingItemWire]) async {
            transport.frames.send(HostedServerMsg(host: nil, msg: .pushWaiting(items: items, badge: items.count)))
            await spin(seconds: 0.1)
        }
        let since = Date().addingTimeInterval(-300)
        let decision = PushWaitingItemWire(itemRef: "dec-1", kind: .decision, host: "tokyo", ref: nil, mayAnswer: true,
                                           agentClass: "claudia", since: since, deadline: since.addingTimeInterval(900),
                                           requestId: "req-1")
        let stays = PushWaitingItemWire(itemRef: "dec-2", kind: .decision, host: "sendai", ref: nil, mayAnswer: false,
                                        agentClass: "perri", since: since, requestId: "req-2")
        let approval = PushWaitingItemWire(itemRef: "app-1", kind: .approval, host: "sendai", ref: nil, mayAnswer: true,
                                           agentClass: "fred", since: since, tag: "claudia-7f3a9c")
        let job = PushWaitingItemWire(itemRef: "job-1", kind: .mother, host: "kobe", ref: "Job 3f9a1c2e")
        let review = PushWaitingItemWire(itemRef: "pr-1", kind: .review, host: "kobe", ref: "PR #4821")
        let ending = PushWaitingItemWire(itemRef: "gone-1", kind: .decision, host: "tokyo", ref: nil, mayAnswer: true,
                                         requestId: "req-gone")
        await send([decision, stays, approval, job, review, ending])
        await send([decision, stays, approval, job, review])   // `ending` leaves: Just answered

        let host = UIHostingController(rootView:
            List { WaitingOnYouSection(push: push, now: Date()) }
                .environmentObject(store)
                .environmentObject(session))
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 390, height: 844))
        window.rootViewController = host
        window.makeKeyAndVisible()
        await spin(seconds: 0.5)

        XCTAssertEqual(push.waiting.count, 5)
        XCTAssertEqual(push.departed.map(\.item.itemRef), ["gone-1"])
        XCTAssertNotNil(host.view, "the list drew")

        await send([])   // everything answered: the section must redraw without trapping
        await spin(seconds: 0.3)
        window.isHidden = true
    }
}
