// NostromoKit — NotificationActionsTests.swift
//
// The only buttons a Nostromo notification offers (N1):
//   - a decision: "Answer…" (opens the app on the decision card);
//   - an approval: "Deny" (opens the app on the Deny-only confirm), destructive, needs an unlocked device;
//   - Mother, review and summary: none.
// There is NO Allow or Approve button on any category, whatever it is called. A response that is not one of
// our two buttons (the default tap, a dismissal) names no action.

import XCTest
@testable import NostromoKit

final class NotificationActionsTests: XCTestCase {

    // MARK: - The category table

    func testADecisionOffersExactlyOneActionAnswerThatOpensTheApp() {
        let actions = NotificationActions.actions(forCategory: "nostromo.decision")
        XCTAssertEqual(actions.count, 1)
        let answer = actions.first
        XCTAssertEqual(answer?.identifier, "nostromo.action.answer")
        XCTAssertEqual(answer?.title, "Answer…")
        XCTAssertEqual(answer?.kind, .answer)
        XCTAssertEqual(answer?.foreground, true, "it opens the app")
        XCTAssertEqual(answer?.destructive, false)
    }

    func testAnApprovalOffersExactlyOneActionDenyThatIsDestructiveAndNeedsAnUnlockedDevice() {
        let actions = NotificationActions.actions(forCategory: "nostromo.approval")
        XCTAssertEqual(actions.count, 1)
        let deny = actions.first
        XCTAssertEqual(deny?.identifier, "nostromo.action.deny")
        XCTAssertEqual(deny?.title, "Deny")
        XCTAssertEqual(deny?.kind, .deny)
        XCTAssertEqual(deny?.foreground, true, "it opens the app: nothing is signed in the background")
        XCTAssertEqual(deny?.destructive, true)
        XCTAssertEqual(deny?.authenticationRequired, true)
    }

    func testMotherReviewAndSummaryOfferNoActions() {
        for category in ["nostromo.mother", "nostromo.review", "nostromo.summary"] {
            XCTAssertTrue(NotificationActions.actions(forCategory: category).isEmpty, category)
        }
    }

    func testACategoryWeDoNotKnowOffersNoActions() {
        for category in ["", "nostromo.unknown", "nostromo.allow", "com.example.other"] {
            XCTAssertTrue(NotificationActions.actions(forCategory: category).isEmpty, category)
        }
    }

    func testEveryKindOfPushHasACategoryTheTableCovers() {
        for kind in [PushPayload.Kind.mother, .decision, .review, .summary, .approval] {
            XCTAssertTrue(NotificationActions.categoryIdentifiers.contains("nostromo.\(kind.rawValue)"),
                          "\(kind) has a category")
        }
        XCTAssertEqual(Set(NotificationActions.categoryIdentifiers).count, NotificationActions.categoryIdentifiers.count)
    }

    // MARK: - No Allow, anywhere

    func testNoCategoryEverOffersAnAllowOrApproveAction() {
        let categories = NotificationActions.categoryIdentifiers + ["nostromo.allow", "nostromo.approve"]
        var seen = 0
        for category in categories {
            for action in NotificationActions.actions(forCategory: category) {
                seen += 1
                for text in [action.identifier, action.title] {
                    XCTAssertFalse(text.lowercased().contains("allow"), "\(category): \(text)")
                    XCTAssertFalse(text.lowercased().contains("approve"), "\(category): \(text)")
                }
            }
        }
        XCTAssertEqual(seen, 2, "the table is exactly Answer and Deny")
    }

    func testEveryActionOpensTheAppAndNoneRunsInTheBackground() {
        for category in NotificationActions.categoryIdentifiers {
            for action in NotificationActions.actions(forCategory: category) {
                XCTAssertTrue(action.foreground, "\(category): \(action.identifier)")
            }
        }
    }

    // MARK: - Which button was tapped

    func testAResponseIdentifierMapsToItsAction() {
        XCTAssertEqual(NotificationActions.kind(forIdentifier: "nostromo.action.answer"), .answer)
        XCTAssertEqual(NotificationActions.kind(forIdentifier: "nostromo.action.deny"), .deny)
        XCTAssertEqual(NotificationActions.kind(forIdentifier: NotificationActions.answer.identifier), .answer)
        XCTAssertEqual(NotificationActions.kind(forIdentifier: NotificationActions.deny.identifier), .deny)
    }

    func testTheDefaultTapAndADismissalNameNoAction() {
        for identifier in ["com.apple.UNNotificationDefaultActionIdentifier",
                           "com.apple.UNNotificationDismissActionIdentifier", ""] {
            XCTAssertNil(NotificationActions.kind(forIdentifier: identifier), identifier)
        }
    }

    func testNoIdentifierMapsToAnAllowAction() {
        for identifier in ["nostromo.action.allow", "nostromo.action.approve", "nostromo.action.allow_once",
                           "allow", "approve", "NOSTROMO.ACTION.ANSWER"] {
            XCTAssertNil(NotificationActions.kind(forIdentifier: identifier), identifier)
        }
    }
}
