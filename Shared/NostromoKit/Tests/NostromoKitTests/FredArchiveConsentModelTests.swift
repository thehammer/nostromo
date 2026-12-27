// NostromoKit — FredArchiveConsentModelTests.swift
//
// Whether the Mac app may offer "archive" for a mail row, and the consent sheet that asks for the
// permission first. Decided from plain values (what the daemon reports, whether it is connected,
// which button was pressed), so none of it needs a window.

import XCTest
@testable import NostromoKit

final class FredArchiveConsentModelTests: XCTestCase {

    private typealias Phase = FredArchiveConsentModel.Phase

    private let allCapabilities: [FredArchiveCapability] =
        [.unsupported, .off, .signingIn, .on, .failed, .adminApprovalRequired]

    /// A sheet opened on `capability` whose Grant button was then pressed while connected.
    private func waiting(openedOn capability: FredArchiveCapability = .off) -> FredArchiveConsentModel {
        var model = FredArchiveConsentModel(capability: capability)
        model.grantPressed(isConnected: true)
        return model
    }

    /// One sheet in each phase, each reached the way a person would get there.
    private func modelInEveryPhase() -> [(phase: Phase, model: FredArchiveConsentModel)] {
        let asking = FredArchiveConsentModel(capability: .off)

        var staysOff = asking
        staysOff.notNowPressed()

        var needsAdmin = waiting()
        needsAdmin.update(capability: .adminApprovalRequired)

        var granted = waiting()
        granted.update(capability: .on)

        return [(.asking, asking), (.waiting, waiting()), (.staysOff, staysOff),
                (.needsAdmin, needsAdmin), (.granted, granted)]
    }

    // MARK: - Availability

    func testADisconnectedAppReportsDisconnectedWhateverTheCapability() {
        for capability in allCapabilities {
            XCTAssertEqual(FredArchiveAvailability.derive(capability: capability, isConnected: false),
                           .disconnected, "\(capability)")
        }
    }

    func testConnectedAvailabilityFollowsTheCapability() {
        let expected: [(FredArchiveCapability, FredArchiveAvailability)] = [
            (.unsupported, .unsupported),
            (.on, .available),
            (.off, .needsPermission),
            (.signingIn, .needsPermission),
            (.failed, .needsPermission),
            (.adminApprovalRequired, .needsPermission),
        ]
        for (capability, availability) in expected {
            XCTAssertEqual(FredArchiveAvailability.derive(capability: capability, isConnected: true),
                           availability, "\(capability)")
        }
    }

    func testTheTooltipExplainsAMissingPermission() {
        XCTAssertEqual(FredArchiveAvailability.needsPermission.tooltip,
                       "Needs permission to change your mailbox")
    }

    func testTheTooltipExplainsALostConnection() {
        XCTAssertEqual(FredArchiveAvailability.disconnected.tooltip, "Not connected to nostromd")
    }

    func testThereIsNoTooltipWhenArchiveIsAvailableOrUnsupported() {
        XCTAssertNil(FredArchiveAvailability.available.tooltip)
        XCTAssertNil(FredArchiveAvailability.unsupported.tooltip)
    }

    // MARK: - Opening the sheet

    func testASheetOpenedDuringSignInStartsWaiting() {
        XCTAssertEqual(FredArchiveConsentModel(capability: .signingIn).phase, .waiting)
    }

    func testASheetOpenedOtherwiseStartsByAsking() {
        for capability in allCapabilities where capability != .signingIn {
            XCTAssertEqual(FredArchiveConsentModel(capability: capability).phase, .asking, "\(capability)")
        }
    }

    // MARK: - Grant permission

    func testPermissionCanBeGrantedOnlyWhileAskingAndConnected() {
        for (phase, model) in modelInEveryPhase() {
            XCTAssertEqual(model.canGrant(isConnected: true), phase == .asking, "\(phase)")
            XCTAssertFalse(model.canGrant(isConnected: false), "\(phase)")
        }
    }

    func testPressingGrantWhileConnectedStartsWaiting() {
        XCTAssertEqual(waiting().phase, .waiting)
    }

    func testPressingGrantWhileDisconnectedDoesNothing() {
        var model = FredArchiveConsentModel(capability: .off)

        model.grantPressed(isConnected: false)

        XCTAssertEqual(model.phase, .asking)
    }

    func testPressingGrantOutsideAskingDoesNothing() {
        for (phase, start) in modelInEveryPhase() where phase != .asking {
            var model = start

            model.grantPressed(isConnected: true)

            XCTAssertEqual(model.phase, phase)
        }
    }

    // MARK: - Not now and Cancel

    func testNotNowLeavesArchiveOff() {
        var model = FredArchiveConsentModel(capability: .off)

        model.notNowPressed()

        XCTAssertEqual(model.phase, .staysOff)
    }

    func testNotNowDoesNothingOutsideAsking() {
        for (phase, start) in modelInEveryPhase() where phase != .asking {
            var model = start

            model.notNowPressed()

            XCTAssertEqual(model.phase, phase)
        }
    }

    func testCancellingTheWaitLeavesArchiveOff() {
        var model = waiting()

        model.cancelPressed()

        XCTAssertEqual(model.phase, .staysOff)
    }

    func testCancellingASignInThatWasAlreadyRunningLeavesArchiveOff() {
        var model = FredArchiveConsentModel(capability: .signingIn)

        model.cancelPressed()

        XCTAssertEqual(model.phase, .staysOff)
    }

    func testCancelDoesNothingOutsideWaiting() {
        for (phase, start) in modelInEveryPhase() where phase != .waiting {
            var model = start

            model.cancelPressed()

            XCTAssertEqual(model.phase, phase)
        }
    }

    // MARK: - What the daemon reports while waiting

    func testPermissionTurningOnEndsTheWaitAsGranted() {
        var model = waiting()

        model.update(capability: .on)

        XCTAssertEqual(model.phase, .granted)
    }

    func testAFailedSignInLeavesArchiveOff() {
        var model = waiting()
        model.update(capability: .signingIn)

        model.update(capability: .failed)

        XCTAssertEqual(model.phase, .staysOff)
    }

    func testANewFailureEndsTheWaitEvenIfSignInWasNeverReported() {
        var model = waiting()

        model.update(capability: .failed)

        XCTAssertEqual(model.phase, .staysOff)
    }

    func testAnAdminRequirementEndsTheWaitByNamingTheAdmin() {
        var model = waiting()
        model.update(capability: .signingIn)

        model.update(capability: .adminApprovalRequired)

        XCTAssertEqual(model.phase, .needsAdmin)
    }

    func testSignInEndingWithPermissionStillOffLeavesArchiveOff() {
        var model = waiting()
        model.update(capability: .signingIn)

        model.update(capability: .off)

        XCTAssertEqual(model.phase, .staysOff)
    }

    func testASignInAlreadyRunningAtOpeningThatEndsOffLeavesArchiveOff() {
        var model = FredArchiveConsentModel(capability: .signingIn)

        model.update(capability: .off)

        XCTAssertEqual(model.phase, .staysOff)
    }

    func testOffBeforeAnySignInKeepsWaiting() {
        for opening in [FredArchiveCapability.off, .failed, .adminApprovalRequired] {
            var model = waiting(openedOn: opening)

            model.update(capability: .off)

            XCTAssertEqual(model.phase, .waiting, "\(opening)")
        }
    }

    func testRepeatedSignInReportsKeepWaiting() {
        var model = waiting()

        model.update(capability: .signingIn)
        model.update(capability: .signingIn)

        XCTAssertEqual(model.phase, .waiting)
    }

    // MARK: - A result left over from an earlier attempt

    func testAnOldResultRepeatedAfterGrantDoesNotEndTheWait() {
        for old in [FredArchiveCapability.failed, .adminApprovalRequired] {
            var model = waiting(openedOn: old)

            model.update(capability: old)
            model.update(capability: old)

            XCTAssertEqual(model.phase, .waiting, "\(old)")
        }
    }

    func testAResultReportedWhileStillAskingIsAlsoOld() {
        for old in [FredArchiveCapability.failed, .adminApprovalRequired] {
            var model = FredArchiveConsentModel(capability: .off)
            model.update(capability: old)
            model.grantPressed(isConnected: true)

            model.update(capability: old)

            XCTAssertEqual(model.phase, .waiting, "\(old)")
        }
    }

    func testTheSameResultAfterANewSignInCounts() {
        let expected: [(FredArchiveCapability, Phase)] =
            [(.failed, .staysOff), (.adminApprovalRequired, .needsAdmin)]
        for (result, phase) in expected {
            var model = waiting(openedOn: result)
            model.update(capability: .signingIn)

            model.update(capability: result)

            XCTAssertEqual(model.phase, phase, "\(result)")
        }
    }

    func testTheSameResultAfterADifferentValueCounts() {
        let expected: [(FredArchiveCapability, Phase)] =
            [(.failed, .staysOff), (.adminApprovalRequired, .needsAdmin)]
        for (result, phase) in expected {
            var model = waiting(openedOn: result)
            model.update(capability: .off)

            model.update(capability: result)

            XCTAssertEqual(model.phase, phase, "\(result)")
        }
    }

    func testADifferentResultFromTheOldOneEndsTheWait() {
        var afterFailure = waiting(openedOn: .failed)
        afterFailure.update(capability: .adminApprovalRequired)
        XCTAssertEqual(afterFailure.phase, .needsAdmin)

        var afterAdmin = waiting(openedOn: .adminApprovalRequired)
        afterAdmin.update(capability: .failed)
        XCTAssertEqual(afterAdmin.phase, .staysOff)
    }

    func testPermissionTurningOnAfterAnOldResultIsGranted() {
        for old in [FredArchiveCapability.failed, .adminApprovalRequired] {
            var model = waiting(openedOn: old)

            model.update(capability: .on)

            XCTAssertEqual(model.phase, .granted, "\(old)")
        }
    }

    // MARK: - What the daemon reports in the other phases

    func testASignInStartingWhileAskingStartsWaiting() {
        var model = FredArchiveConsentModel(capability: .off)

        model.update(capability: .signingIn)

        XCTAssertEqual(model.phase, .waiting)
    }

    func testOtherReportsWhileAskingKeepAsking() {
        for capability in [FredArchiveCapability.unsupported, .off, .failed, .adminApprovalRequired] {
            var model = FredArchiveConsentModel(capability: .off)

            model.update(capability: capability)

            XCTAssertEqual(model.phase, .asking, "\(capability)")
        }
    }

    func testPermissionTurningOnIsGrantedFromEveryPhaseExceptStaysOff() {
        for (phase, start) in modelInEveryPhase() where phase != .staysOff {
            var model = start

            model.update(capability: .on)

            XCTAssertEqual(model.phase, .granted, "from \(phase)")
        }
    }

    func testAFinishedSheetIgnoresEveryOtherReport() {
        for (phase, start) in modelInEveryPhase() where phase == .needsAdmin || phase == .granted {
            for capability in allCapabilities where capability != .on {
                var model = start

                model.update(capability: capability)

                XCTAssertEqual(model.phase, phase, "\(capability)")
            }
        }
    }

    func testOnceArchiveStaysOffNoReportChangesTheSheet() {
        var declined = FredArchiveConsentModel(capability: .off)
        declined.notNowPressed()
        var cancelled = waiting()
        cancelled.cancelPressed()

        for start in [declined, cancelled] {
            for capability in allCapabilities {
                var model = start

                model.update(capability: capability)

                XCTAssertEqual(model.phase, .staysOff, "\(capability)")
            }
        }
    }

    // MARK: - Wording

    func testTheSheetSaysExactlyWhatPermissionChanges() {
        XCTAssertEqual(
            FredArchiveWording.whatChanges,
            "Today Nostromo can read your mail and calendar and can't change anything. If you grant permission, it can move a single message from your Inbox to your Archive folder, and back within 5 seconds, when you ask it to with a gesture in the Mac app. Nothing else."
        )
    }

    func testTheButtonLabels() {
        XCTAssertEqual(FredArchiveWording.grantPermission, "Grant permission")
        XCTAssertEqual(FredArchiveWording.notNow, "Not now")
        XCTAssertEqual(FredArchiveWording.cancel, "Cancel")
        XCTAssertEqual(FredArchiveWording.close, "Close")
        XCTAssertEqual(FredArchiveWording.enableArchive, "Enable archive")
        XCTAssertEqual(FredArchiveWording.turnOffArchive, "Turn off archive")
    }

    func testTheSheetSaysArchiveStaysOff() {
        XCTAssertEqual(FredArchiveWording.staysOff, "Archive stays off. Nostromo can still read your mail.")
    }

    func testTheSheetSaysAnAdminHasToApprove() {
        XCTAssertEqual(FredArchiveWording.needsAdmin,
                       "Your Microsoft 365 admin has to approve this permission for Nostromo.")
    }

    func testTheHelpSaysHowToRemoveThePermissionAtMicrosoft() {
        XCTAssertEqual(
            FredArchiveWording.revokeHelp,
            "Turn off archive stops Nostromo from using this permission. To remove it at Microsoft too, go to myapps.microsoft.com, open the menu on the app you registered for Nostromo, choose Manage your application, then revoke its permissions. If an admin approved it, ask the admin."
        )
    }
}
