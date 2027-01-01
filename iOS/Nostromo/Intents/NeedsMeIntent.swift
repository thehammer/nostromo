// Nostromo iOS — NeedsMeIntent.swift
//
// "Does anything need me in Nostromo?": Siri asks the primary and speaks counts only
// (`VoiceAnswer`, in NostromoKit). It runs without opening the app and on a locked phone, so it
// reads only the pairing (a Keychain item readable after the first unlock) and the saved address.
// It loads no store, opens no session socket and marks nothing read.

import AppIntents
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
