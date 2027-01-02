// NostromoKit — ChangesDemandTests.swift
//
// When the phone tells the Macs it is looking at Changes: a lease, renewed while the tab is on screen and
// given back when it is not. Time is a scheduler the test fires by hand.

#if !os(tvOS) && !os(watchOS)
import XCTest
@testable import NostromoKit

private final class HandSchedule {
    private final class Timer {
        let after: TimeInterval
        let repeating: Bool
        let fire: () -> Void
        var cancelled = false
        init(_ after: TimeInterval, _ repeating: Bool, _ fire: @escaping () -> Void) {
            self.after = after; self.repeating = repeating; self.fire = fire
        }
    }
    private var timers: [Timer] = []
    private var running: [Timer] { timers.filter { !$0.cancelled } }

    var intervals: [TimeInterval] { running.map(\.after) }
    var allRepeat: Bool { running.allSatisfy(\.repeating) }

    var schedule: SessionListRefresher.Schedule {
        { after, repeating, fire in
            let timer = Timer(after, repeating, fire)
            self.timers.append(timer)
            return { timer.cancelled = true }
        }
    }

    /// One period passes.
    func tick() { for timer in running { timer.fire() } }
}

@MainActor
final class ChangesDemandTests: XCTestCase {

    private let clock = HandSchedule()
    private var sent: [String] = []
    private var looks = 0

    private func make() -> ChangesDemand {
        ChangesDemand(schedule: clock.schedule,
                      send: { [unowned self] visible, refresh in
                          self.sent.append("visible \(visible), refresh \(refresh)")
                      },
                      onLook: { [unowned self] in self.looks += 1 })
    }

    private let look = "visible true, refresh false"
    private let stop = "visible false, refresh false"
    private let check = "visible true, refresh true"

    private func looking() -> ChangesDemand {
        let demand = make()
        demand.setAppActive(true)
        demand.setLink(connected: true, supported: true)
        demand.setTabShown(true)
        sent = []
        looks = 0
        return demand
    }

    func testItLooksOnlyWhenTheTabIsShownTheAppActiveAndAConnectedMacSupportsIt() {
        for bits in 0..<16 {
            let (shown, active, connected, supported) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0)
            let demand = make()
            sent = []
            demand.setTabShown(shown)
            demand.setAppActive(active)
            demand.setLink(connected: connected, supported: supported)

            let all = shown && active && connected && supported
            XCTAssertEqual(demand.isLooking, all, "case \(bits)")
            XCTAssertEqual(sent, all ? [look] : [], "case \(bits)")
        }
    }

    func testStartingToLookSaysSoOnceAndMarksALook() {
        let demand = make()
        demand.setTabShown(true)
        demand.setAppActive(true)
        demand.setLink(connected: true, supported: true)

        XCTAssertEqual(sent, [look])
        XCTAssertEqual(looks, 1)
    }

    func testTheLeaseIsRenewedEveryMinuteWithoutCountingAsANewLook() {
        let demand = looking()

        XCTAssertEqual(ChangesDemand.renewEvery, 60)
        XCTAssertEqual(clock.intervals, [60])
        XCTAssertTrue(clock.allRepeat)
        clock.tick()
        clock.tick()

        XCTAssertEqual(sent, [look, look])
        XCTAssertEqual(looks, 0)
        XCTAssertTrue(demand.isLooking)
    }

    func testLeavingTheTabOrTheAppGivesTheLeaseBack() {
        let leaves: [(String, @MainActor (ChangesDemand) -> Void)] = [
            ("tab", { $0.setTabShown(false) }),
            ("app", { $0.setAppActive(false) }),
        ]
        for (what, leave) in leaves {
            let demand = looking()
            leave(demand)
            clock.tick()

            XCTAssertEqual(sent, [stop], what)
            XCTAssertFalse(demand.isLooking, what)
            XCTAssertEqual(clock.intervals, [], what)
        }
    }

    func testALostConnectionSendsNothingAndTheNextOneLooksAgain() {
        let demand = looking()

        demand.setLink(connected: false, supported: true)
        clock.tick()
        XCTAssertEqual(sent, [])
        XCTAssertFalse(demand.isLooking)

        demand.setLink(connected: true, supported: true)
        XCTAssertEqual(sent, [look])
    }

    func testSayingTheSameThingAgainSendsNothing() {
        let demand = looking()

        demand.setTabShown(true)
        demand.setAppActive(true)
        demand.setLink(connected: true, supported: true)

        XCTAssertEqual(sent, [])
        XCTAssertEqual(looks, 0)
        XCTAssertEqual(clock.intervals, [60])
    }

    func testRefreshAsksForACheckOnlyWhileLooking() {
        let demand = looking()
        demand.refresh()
        XCTAssertEqual(sent, [check])
        XCTAssertEqual(looks, 1)

        demand.setTabShown(false)
        sent = []
        demand.refresh()
        XCTAssertEqual(sent, [])
        XCTAssertEqual(looks, 1)
    }

    func testUnpairingStopsTheRenewalsAndSaysNothing() {
        let demand = looking()

        demand.reset()
        clock.tick()

        XCTAssertEqual(sent, [])
        XCTAssertEqual(clock.intervals, [])
    }

    func testWithTheTabNeverShownNothingIsEverSent() {
        let demand = make()

        demand.setAppActive(true)
        demand.setLink(connected: true, supported: true)
        demand.refresh()
        demand.setAppActive(false)
        demand.setAppActive(true)
        demand.setLink(connected: false, supported: true)
        demand.setLink(connected: true, supported: true)
        clock.tick()
        demand.reset()

        XCTAssertEqual(sent, [])
        XCTAssertEqual(looks, 0)
    }
}
#endif
