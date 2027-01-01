// Nostromo iOS — NeedsMeIntent.swift
//
// The three questions Siri asks the primary, each answered in counts only (`VoiceAnswer`,
// `VoiceJobsAnswer` and `VoiceReviewsAnswer`, in NostromoKit): does anything need me, how are my
// jobs, and are reviews waiting on me. Each runs without opening the app and on a locked phone, so it
// reads only the pairing (a Keychain item readable after the first unlock), the saved address and,
// for reviews, the stored "review notifications are off" switch. None loads a store, opens a session
// socket or marks anything read.

import AppIntents
import Foundation
import NostromoKit

struct NeedsMeIntent: AppIntent {
    static let title: LocalizedStringResource = "What needs me"
    static let description = IntentDescription("Says how many things need you and how many jobs Mother is running.")
    static let openAppWhenRun: Bool = false
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let answer = await VoiceSummaryClient().ask(credential: KeychainDeviceCredentialStore().load(),
                                                    host: ConnectionSettings.lastAddress,
                                                    port: ConnectionSettings.webSocketPort)
        return .result(dialog: "\(answer.spoken)")
    }
}

struct JobsIntent: AppIntent {
    static let title: LocalizedStringResource = "How are my jobs"
    static let description = IntentDescription("Says how many jobs are running and queued, need you or failed today.")
    static let openAppWhenRun: Bool = false
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let answer = await VoiceSummaryClient().askJobs(credential: KeychainDeviceCredentialStore().load(),
                                                        host: ConnectionSettings.lastAddress,
                                                        port: ConnectionSettings.webSocketPort,
                                                        now: Date(), calendar: .current)
        return .result(dialog: "\(answer.spoken)")
    }
}

struct ReviewsIntent: AppIntent {
    static let title: LocalizedStringResource = "Reviews waiting on me"
    static let description = IntentDescription("Says how many reviews are waiting on you.")
    static let openAppWhenRun: Bool = false
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let answer = await VoiceSummaryClient().askReviews(
            credential: KeychainDeviceCredentialStore().load(),
            host: ConnectionSettings.lastAddress,
            port: ConnectionSettings.webSocketPort,
            reviewsOff: SharedPushState.app.reviewNotificationsOff)
        return .result(dialog: "\(answer.spoken)")
    }
}
