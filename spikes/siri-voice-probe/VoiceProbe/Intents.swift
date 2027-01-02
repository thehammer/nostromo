// The six Siri commands. All run on a locked phone; only the Face ID one may come to the foreground,
// and no signature anywhere is allowed to put up a prompt of its own.

import AppIntents
import LocalAuthentication

// MARK: 1. Signing

struct SigningIntent: AppIntent {
    static let title: LocalizedStringResource = "Test signing"
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed
    static var supportedModes: IntentModes { .background }

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let answer = await trySigning()
        return .result(dialog: "\(answer)")
    }

    @MainActor
    private func trySigning() -> String {
        let run = ProbeRun.begin("signing")
        let held = ProbeState.shared.heldContext
        var spoken: [String] = []
        var logged = [held == nil ? "no held context" : "held context"]
        for key in ProbeKey.allCases {
            // C has no Face ID rule, so it never borrows the context from Arm.
            let context = (key == .c ? nil : held) ?? ProbeKeys.silentContext()
            do {
                try ProbeKeys.signTest(key, context: context)
                spoken.append("\(key.rawValue) yes")
                logged.append("\(key.rawValue) yes")
            } catch {
                spoken.append("\(key.rawValue) no")
                logged.append("\(key.rawValue) no: \(describeError(error))")
            }
        }
        run.end(logged.joined(separator: "; "))
        return spoken.joined(separator: ", ") + "."
    }
}

// MARK: 2. Conversation

struct ConversationIntent: AppIntent {
    static let title: LocalizedStringResource = "Test conversation"
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed
    static var supportedModes: IntentModes { .background }

    @Parameter(title: "Reply")
    var reply: String?

    private static let summary = "Message from Paper Lantern: the invented garden report is ready."
    private static let fullText = """
        The invented garden report is ready. Twelve pretend tomato plants are doing well, \
        the imaginary shed needs a new hinge, and nobody has watered the made-up fern. \
        That is the end of the message.
        """

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let run = await ProbeRun.begin("conversation")
        var stage = "three way question"
        var asked = Date()
        do {
            let next = IntentChoiceOption(title: "Next")
            let readAll = IntentChoiceOption(title: "Read it all")
            let replyOption = IntentChoiceOption(title: "Reply")
            var question = "\(Self.summary) Next, read it all, or reply?"
            var readCount = 0
            while true {
                asked = Date()
                await run.note("asking the three way question")
                let choice = try await requestChoice(between: [next, readAll, replyOption, .cancel],
                                                     dialog: "\(question)")
                if choice == replyOption { break }
                if choice == next {
                    await run.end("chose next")
                    return .result(dialog: "That was the only message. Test finished.")
                }
                if choice != readAll {
                    await run.end("cancel chosen at the three way question")
                    return .result(dialog: "Cancelled. Nothing was sent.")
                }
                readCount += 1
                if readCount > 2 {
                    await run.end("chose read it all three times")
                    return .result(dialog: "Test finished. Nothing was sent.")
                }
                question = "\(Self.fullText) Next, read it all, or reply?"
            }

            stage = "dictation"
            asked = Date()
            await run.note("asking for dictation")
            let dictated: String? = try await $reply.requestValue("What is your reply?")
            guard let dictated, !dictated.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                await run.end("empty reply (silence, or nothing heard)")
                return .result(dialog: "I heard nothing. Nothing was sent.")
            }

            stage = "send question"
            asked = Date()
            await run.note("asking whether to send")
            try await requestConfirmation(actionName: .send,
                                          dialog: "Your reply is: \(dictated). Send it?")

            stage = "sign with C"
            asked = Date()
            try await MainActor.run {
                try ProbeKeys.signTest(.c, context: ProbeKeys.silentContext())
            }
            await run.end("confirmed and signed with C")
            return .result(dialog: "Test finished. Nothing was sent.")
        } catch {
            // Only the domain and code are logged. A no, a cancel and silence are told apart by the
            // stage, the code and how long it waited.
            let waited = String(format: "%.1f", Date().timeIntervalSince(asked))
            if stage == "sign with C" {
                await run.end("confirmed, then signing with C failed: \(describeError(error))")
            } else {
                let kind = error is CancellationError ? "task cancelled" : "ended without an answer"
                await run.end("\(kind) at \(stage) after waiting \(waited)s: \(describeError(error))")
            }
            throw error
        }
    }
}

// MARK: 3. Face ID

struct FaceIDIntent: AppIntent {
    static let title: LocalizedStringResource = "Test Face ID"
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed
    static var supportedModes: IntentModes { [.background, .foreground(.dynamic)] }

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let run = await ProbeRun.begin("face id")
        var stage = "continue in foreground"
        do {
            try await continueInForeground("This needs Face ID.", alwaysConfirm: false)
            stage = "Face ID"
            let context = LAContext()
            context.touchIDAuthenticationAllowableReuseDuration = 0
            _ = try await context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics,
                                                 localizedReason: "Sign the test message with key A")
            context.interactionNotAllowed = true
            stage = "sign with A"
            try await MainActor.run { try ProbeKeys.signTest(.a, context: context) }
            context.invalidate()
            await run.end("Face ID passed and A signed")
            return .result(dialog: "Face ID worked and key A signed.")
        } catch {
            await run.end("failed at \(stage): \(describeError(error))")
            return .result(dialog: "The Face ID test failed at \(stage).")
        }
    }
}

// MARK: 4. Waiting

struct WaitingIntent: AppIntent {
    static let title: LocalizedStringResource = "Test waiting"
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed
    static var supportedModes: IntentModes { .background }

    @Parameter(title: "Seconds")
    var seconds: Int?

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let run = await ProbeRun.begin("waiting")
        var asked: Int?
        do {
            let answer: Int? = try await $seconds.requestValue("How many seconds?")
            let wait = min(max(answer ?? 0, 0), 900)
            asked = wait
            // A second line with the number, so a killed run shows how long it was asked to wait.
            let sleep = await ProbeRun.begin("waiting sleep", "start, \(wait)s asked")
            do {
                try await Task.sleep(for: .seconds(wait))
                await sleep.end("slept \(wait)s")
            } catch {
                await sleep.end("cut off: \(describeError(error))")
                throw error
            }
            await run.end("waited \(wait)s and returned the reply; note whether Siri spoke it")
            return .result(dialog: "I waited \(wait) seconds.")
        } catch {
            let number = asked.map { "\($0)s asked" } ?? "no number given"
            await run.end("cut off or cancelled, \(number): \(describeError(error))")
            throw error
        }
    }
}

// MARK: 5. Long reading

enum ReadingLength: String, AppEnum {
    case short, medium, long

    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Length"
    static let caseDisplayRepresentations: [ReadingLength: DisplayRepresentation] = [
        .short: "Short",
        .medium: "Medium",
        .long: "Long",
    ]

    var words: Int {
        switch self {
        case .short: return 60
        case .medium: return 150
        case .long: return 300
        }
    }

    /// Exactly `words` invented words, the last eight being the closing sentence.
    var text: String {
        let closing = "The purple walrus has now closed the library."
        let filler = ("A small invented boat drifted past the pretend lighthouse while three made-up "
            + "gardeners counted imaginary apples and wondered whether the weather would stay calm")
            .split(separator: " ")
        let needed = words - closing.split(separator: " ").count
        let body = (0..<needed).map { String(filler[$0 % filler.count]) }.joined(separator: " ")
        return "\(body). \(closing)"
    }
}

struct LongReadingIntent: AppIntent {
    static let title: LocalizedStringResource = "Test long reading"
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed
    static var supportedModes: IntentModes { .background }

    @Parameter(title: "Length")
    var length: ReadingLength?

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let run = await ProbeRun.begin("long reading")
        do {
            let answer: ReadingLength? = try await $length.requestValue("Short, medium or long?")
            let chosen = answer ?? .short
            await run.end("handed Siri \(chosen.words) words")
            return .result(dialog: "\(chosen.text)")
        } catch {
            await run.end("ended with error: \(describeError(error))")
            throw error
        }
    }
}

// MARK: 6. Talk to a session

struct SessionEntity: AppEntity {
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Session"
    static let defaultQuery = SessionQuery()

    /// The row in the names list, from 1.
    let id: Int
    let name: String

    var displayRepresentation: DisplayRepresentation { DisplayRepresentation(title: "\(name)") }

    static func all() -> [SessionEntity] {
        SessionNames.load().enumerated().map { SessionEntity(id: $0.offset + 1, name: $0.element) }
    }
}

struct SessionQuery: EntityStringQuery {
    func entities(for identifiers: [Int]) async throws -> [SessionEntity] {
        SessionEntity.all().filter { identifiers.contains($0.id) }
    }

    func entities(matching string: String) async throws -> [SessionEntity] {
        let found = SessionEntity.all().filter { $0.name.localizedCaseInsensitiveContains(string) }
        if found.isEmpty {
            let run = await ProbeRun.begin("name")
            await run.end("no match")
        }
        return found
    }

    func suggestedEntities() async throws -> [SessionEntity] {
        SessionEntity.all()
    }
}

struct TalkIntent: AppIntent {
    static let title: LocalizedStringResource = "Talk to a session"
    static let authenticationPolicy: IntentAuthenticationPolicy = .alwaysAllowed
    static var supportedModes: IntentModes { .background }

    @Parameter(title: "Session")
    var session: SessionEntity

    func perform() async throws -> some IntentResult & ProvidesDialog {
        let run = await ProbeRun.begin("name")
        await run.end("matched row \(session.id)")
        return .result(dialog: "I matched \(session.name).")
    }
}

// MARK: Phrases

struct VoiceProbeShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(intent: SigningIntent(),
                    phrases: ["Test signing in \(.applicationName)"],
                    shortTitle: "Test signing", systemImageName: "signature")
        AppShortcut(intent: ConversationIntent(),
                    phrases: ["Test conversation in \(.applicationName)"],
                    shortTitle: "Test conversation", systemImageName: "bubble.left.and.bubble.right")
        AppShortcut(intent: FaceIDIntent(),
                    phrases: ["Test Face ID in \(.applicationName)"],
                    shortTitle: "Test Face ID", systemImageName: "faceid")
        AppShortcut(intent: WaitingIntent(),
                    phrases: ["Test waiting in \(.applicationName)"],
                    shortTitle: "Test waiting", systemImageName: "hourglass")
        AppShortcut(intent: LongReadingIntent(),
                    phrases: ["Test long reading in \(.applicationName)"],
                    shortTitle: "Test long reading", systemImageName: "text.book.closed")
        AppShortcut(intent: TalkIntent(),
                    phrases: ["Talk to \(\.$session) in \(.applicationName)"],
                    shortTitle: "Talk to a session", systemImageName: "person.wave.2")
    }
}
