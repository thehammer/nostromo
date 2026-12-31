import Foundation
import NostromoKit
import os

/// Wire-decode complaints. Deliberately its own category: a lenient decoder
/// that drops something it could not understand must say so somewhere, or the
/// operator has no way to tell a client that discarded data from a daemon that
/// never sent any.
private let wireLog = Logger(subsystem: "dev.nostromo.mac", category: "wire")

// MARK: - QuickAction

/// A pre-set action that can be triggered from a pill button in a REPL-backed focus.
struct QuickAction: Codable, Hashable {
    let id: String        // stable identifier e.g. "perri-start-reviewing"
    let label: String     // button text e.g. "Start Reviewing"
    let prompt: String    // message to send; empty string means "clear only"
    let clearFirst: Bool  // if true, call session.newSession() before sending

    /// Generic "wipe the conversation" action shown on every REPL-backed focus.
    static let clearContext = QuickAction(
        id: "clear-context", label: "Clear Context", prompt: "", clearFirst: true
    )

    /// Summarize the conversation to free context. Sends the typed `/compact` (the same path as typing
    /// it, so the daemon answers with one muted record), and keeps the session and its transcript.
    static let compact = QuickAction(
        id: "compact", label: "Compact", prompt: "/compact", clearFirst: false
    )

    /// The strip every REPL focus without quick actions of its own shows, in order.
    static let replDefaults: [QuickAction] = [.clearContext, .compact]

    /// The tooltip and VoiceOver help of an action that has one; nil for the rest.
    var help: String? {
        id == Self.compact.id ? Self.compactHelp : nil
    }

    static let compactHelp = "Compact: Claude summarizes the conversation to free context. The transcript stays on screen. Unavailable while a turn is running."

    /// What VoiceOver reads for the button, when it differs from the visible label.
    var accessibilityName: String {
        id == Self.compact.id ? "Compact conversation" : label
    }

    /// `id` of the built-in "Reset Layout" action (see `Focus.builtIns`).
    /// `ReplView.runQuickAction` matches on this to trigger the D5 client-side
    /// side effect (clear saved ratios, rebuild from the daemon's tree) in
    /// addition to sending `prompt`.
    static let resetLayoutActionID = "perri-reset-layout"
}

// MARK: - Focus

struct Focus: Codable, Hashable, Identifiable {
    var id: String           // "fred"/"mother"/"perri"/"teri"/"huey" for built-ins; UUID string for dynamic
    var agentTag: String     // claude agent name e.g. "claudia", "cody"
    var projectPath: String? // nil for built-ins; absolute path e.g. "/Users/hammer/Code/admin-portal"
    var isBuiltIn: Bool
    var quickActions: [QuickAction] = []
    /// Org section for sidebar grouping: "Carefeed", "Personal", or nil (legacy; resolved via effectiveOrg).
    var org: String? = nil
    /// Phase 2: auto-generated session summary for disambiguation. Nil until Phase 2 ships.
    var sessionSummary: String? = nil
    /// The tag the *daemon* knows this focus by, for a focus the daemon created
    /// itself (`nostromo.create_focus`). Nil for every focus this app created,
    /// which is the overwhelming majority — see `sessionTag`.
    var daemonTag: String? = nil
    /// Optional user-chosen name (create sheet / sidebar "Rename…"). Nil = default naming.
    var label: String? = nil
    /// The model chosen in the create sheet (family alias), sent to the daemon with the focus
    /// registry until it has recorded it. Nil when the user left the pickers alone.
    var initialModel: String? = nil
    /// The effort chosen in the create sheet. Nil: the model's default.
    var initialEffort: String? = nil
    /// Set when this focus was made by resuming a conversation from History; the sidebar says
    /// "resumed · date" until the first new message is sent.
    var resumedAt: Date? = nil
    /// A focus with no codebase: it runs in its own private folder (`workingDirectory`) and `projectPath`
    /// stays nil, so everything that means "the repo" (branch, PR, repo grouping) stays off for it.
    var noCodebase: Bool = false
    /// The private folder a no-codebase focus runs in. Only meaningful with `noCodebase`.
    var workingDirectory: String? = nil
    /// "Keep Session Running": the daemon keeps a session up for this focus. On unless the operator opts out.
    /// A `focuses.json` written before this existed decodes as `true`.
    var keepRunning: Bool = true

    /// Where this focus's session, and a new Terminal, run: the repo, or a no-codebase focus's folder.
    /// Nil makes the daemon use the home folder. Never use this for "the repo": that is `projectPath`.
    var sessionWorkingDirectory: String? {
        projectPath ?? (noCodebase ? workingDirectory : nil)
    }

    /// "resumed · <date>" while a focus made from History has not been written to yet.
    var resumedLabel: String? {
        guard let at = resumedAt else { return nil }
        return "resumed \u{00B7} " + at.formatted(date: .abbreviated, time: .omitted)
    }

    /// Longest label the UI accepts.
    static let maxLabelLength = 60

    /// Is this a Perri focus: its agent's bare name (through a plugin qualifier,
    /// case-insensitive) is `perri`. The daemon's `is_perri_agent` rule.
    var isPerriFocus: Bool {
        let bare = agentTag.trimmingCharacters(in: .whitespaces)
            .split(separator: ":", omittingEmptySubsequences: false).last.map(String.init) ?? ""
        return bare.trimmingCharacters(in: .whitespaces).lowercased() == "perri"
    }

    /// Cleans, trims, caps at `maxLabelLength` characters, and maps blank to nil.
    /// Cleaning: line breaks and tabs become spaces; other control, bidi, zero-width and
    /// line-separator characters are dropped (a label is one visible line). Trim happens
    /// before the cap so leading spaces never eat the budget; a cut can leave trailing
    /// whitespace, so trim again.
    static func normalizedLabel(_ raw: String?) -> String? {
        guard let raw else { return nil }
        var cleaned = String.UnicodeScalarView()
        for scalar in raw.unicodeScalars {
            switch scalar.value {
            case 0x0A, 0x0D, 0x09, 0x2028, 0x2029: cleaned.append(" ")
            case 0x00...0x1F, 0x7F...0x9F, 0x200B...0x200F, 0x202A...0x202E, 0x2060...0x206F, 0xFEFF: continue
            default: cleaned.append(scalar)
            }
        }
        let trimmed = String(cleaned).trimmingCharacters(in: .whitespacesAndNewlines)
        let capped = String(trimmed.prefix(maxLabelLength))
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return capped.isEmpty ? nil : capped
    }

    /// Repo display name derived from the last path component of `projectPath`,
    /// converting kebab-case to Title Case (e.g. "admin-portal" → "Admin Portal").
    var repoName: String? {
        guard let path = projectPath else { return nil }
        return URL(fileURLWithPath: path).lastPathComponent
            .split(separator: "-").map { $0.capitalized }.joined(separator: " ")
    }

    var displayName: String {
        if let label = Focus.normalizedLabel(label) { return label }
        if noCodebase { return "\(agentTag.capitalized) (no codebase)" }
        guard let repo = repoName else { return agentTag.capitalized }
        return "\(agentTag.capitalized) in \(repo)"
    }

    /// The tag the daemon addresses this focus by — the key for pane content,
    /// layouts, session routing and the registry push.
    ///
    /// A daemon-created focus arrives already *having* a tag, so `daemonTag`
    /// is returned verbatim and the derivation below is skipped. That
    /// derivation is only meaningful for a focus this app minted, whose `id`
    /// is a UUID: applied to a daemon focus it mangles the tag rather than
    /// deriving one, because `NostromodClient.FocusMetaWire.toFocus()` stores
    /// the wire tag in `id`. `cody-core-1234` (agent `cody`) came back out as
    /// `cody-` + `cody-cor` = `cody-cody-cor`, a tag naming nothing, which
    /// broke two things at once: the Mac pushed that phantom into the daemon's
    /// focus registry as a brand-new focus, and every client-side lookup
    /// (`focusLayouts`, `session(for:)`, per-focus eviction) missed the real
    /// tag the daemon broadcasts under, so a daemon-created focus's panes
    /// never painted.
    var sessionTag: String {
        if let daemonTag, !daemonTag.isEmpty { return daemonTag }
        return isBuiltIn ? agentTag : "\(agentTag)-\(id.prefix(8))"
    }

    /// Resolved org bucket for sidebar grouping. Legacy focuses (saved before the `org`
    /// field existed) have `org == nil`: project sessions fall under "Carefeed", pathless
    /// ones under "Personal".
    var effectiveOrg: String {
        if noCodebase { return "Personal" }
        if let org, !org.isEmpty { return org }
        return projectPath == nil ? "Personal" : "Carefeed"
    }

    // NOTE: `init(from:)` is deliberately in an extension below rather than here —
    // declaring any initializer in the body would suppress the memberwise init
    // that most of the app constructs `Focus` with.

    static let builtIns: [Focus] = [
        Focus(id: "fred",   agentTag: "fred",   projectPath: nil, isBuiltIn: true, org: "Carefeed"),
        Focus(id: "mother", agentTag: "mother", projectPath: nil, isBuiltIn: true, org: "Carefeed"),
        Focus(id: "perri",  agentTag: "perri",  projectPath: nil, isBuiltIn: true,
              quickActions: [
                  QuickAction(
                      id: "perri-start-reviewing",
                      label: "Start Reviewing",
                      prompt: "start reviewing",
                      clearFirst: true
                  ),
                  QuickAction(
                      id: QuickAction.resetLayoutActionID,
                      label: "Reset Layout",
                      prompt: "apply your standard layout",
                      clearFirst: false
                  ),
              ], org: "Carefeed"),
        Focus(id: "teri",   agentTag: "teri",   projectPath: nil, isBuiltIn: true, org: "Carefeed"),
        // Appended, so no index shifts. Huey is a personal agent: it reads the user's own work.
        Focus(id: "huey",   agentTag: "huey",   projectPath: nil, isBuiltIn: true, org: "Personal"),
    ]

    /// The built-ins the daemon actually runs, in canonical order.
    static func builtIns(enabled: EnabledAgents) -> [Focus] {
        builtIns.filter { enabled.isEnabled($0.agentTag) }
    }

    /// Mother can never be switched off, so this is always present.
    static var mother: Focus { builtIns.first { $0.id == "mother" }! }
}

extension Focus {
    /// Hand-written because Swift's synthesized `Decodable` ignores property
    /// default values.
    ///
    /// `quickActions` is non-optional with a default, so the synthesized decoder
    /// demands the key: a `Focus` written to the registry before that property
    /// existed did not fail to decode *that field*, it failed to decode at all,
    /// and took the whole saved focus list with it. The optionals are fine — the
    /// synthesized decoder already treats a missing key as nil — it is only the
    /// non-optional-with-a-default that has to be said out loud.
    ///
    /// (Found by making `make mac-test` able to fail. The test asserting this had
    /// been red for some time behind a target that always exited 0.)
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id             = try c.decode(String.self, forKey: .id)
        agentTag       = try c.decode(String.self, forKey: .agentTag)
        projectPath    = try c.decodeIfPresent(String.self, forKey: .projectPath)
        isBuiltIn      = try c.decode(Bool.self, forKey: .isBuiltIn)
        quickActions   = try c.decodeIfPresent([QuickAction].self, forKey: .quickActions) ?? []
        org            = try c.decodeIfPresent(String.self, forKey: .org)
        sessionSummary = try c.decodeIfPresent(String.self, forKey: .sessionSummary)
        // Additive and optional: a `focuses.json` written before this field
        // existed decodes it as nil and keeps exactly the `sessionTag` it had.
        daemonTag      = try c.decodeIfPresent(String.self, forKey: .daemonTag)
        // Additive and optional: a `focuses.json` written before labels existed
        // decodes as nil (default naming).
        label          = try c.decodeIfPresent(String.self, forKey: .label)
        initialModel   = try c.decodeIfPresent(String.self, forKey: .initialModel)
        initialEffort  = try c.decodeIfPresent(String.self, forKey: .initialEffort)
        // Additive and optional: absent in every `focuses.json` written before History.
        resumedAt      = try c.decodeIfPresent(Date.self, forKey: .resumedAt)
        // Additive: absent in every `focuses.json` written before No codebase.
        noCodebase       = try c.decodeIfPresent(Bool.self, forKey: .noCodebase) ?? false
        workingDirectory = try c.decodeIfPresent(String.self, forKey: .workingDirectory)
        // Additive: absent in every `focuses.json` written before Keep Session Running (= kept running).
        keepRunning      = try c.decodeIfPresent(Bool.self, forKey: .keepRunning) ?? true

        // Self-heal a daemon-created focus persisted before `daemonTag` existed.
        //
        // Such an entry has the daemon's wire tag sitting in `id` and no
        // `daemonTag`, so `sessionTag` re-derives `agentTag-id.prefix(8)` —
        // which for `cody-core-1234` (agent `cody`) is `cody-cody-cor`, a tag
        // naming nothing. The focus then renders `FocusLayoutModel.initial`
        // forever and no pane content ever reaches it, because every
        // client-side lookup misses the tag the daemon actually broadcasts
        // under. Leaving that to "delete and recreate the focus" was the
        // status quo; backfilling is cheap and ends it.
        //
        // Each clause is load-bearing:
        //   • `daemonTag == nil`      — already-migrated and newly-created
        //                               focuses are untouched.
        //   • `!isBuiltIn`            — built-in ids (`perri`, `fred`, …) are
        //                               non-UUID too, but never held a wire tag.
        //   • `UUID(uuidString:)==nil`— the discriminator. `CreateFocusSheet`
        //                               mints app focuses with `UUID().uuidString`;
        //                               `FocusMetaWire.toFocus()` puts the wire
        //                               tag in `id`. Those are the only two
        //                               producers of a persisted non-built-in
        //                               focus, so a non-UUID `id` on one can
        //                               only have come from the daemon.
        //
        // Only `daemonTag` is backfilled — `id` is deliberately left alone. It
        // is the focus's identity for every other consumer, and rewriting it
        // would re-key client-side state, which is the failure this migration
        // exists to end rather than repeat.
        //
        // Idempotent and self-persisting: the next `FocusStore.save()` writes
        // the backfilled tag through, and until then this simply re-runs on the
        // next launch. That is why there is no migration flag and no schema
        // version bump here — please don't add one.
        if daemonTag == nil, !isBuiltIn, UUID(uuidString: id) == nil {
            daemonTag = id
        }
    }
}

// MARK: - Mother — job phase types (Wedge C)

/// State of one agent phase within a Mother job.
/// Unknown strings (from future broker versions) silently decode as `.pending`.
enum JobPhaseState: String, Equatable {
    case pending, running, completed
}

/// One agent step within a Mother job or pipeline cycle.
///
/// All fields are decoded defensively: missing keys / unknown values never throw.
struct JobPhase: Decodable, Equatable {
    let agent:       String
    let requestType: String?
    let state:       JobPhaseState
    let startedAt:   Date?
    let finishedAt:  Date?
    /// Findings count (review phases only; nil for non-review or zero-findings phases).
    let findings:    Int?

    enum CodingKeys: String, CodingKey {
        case agent
        case requestType = "request_type"
        case state
        case startedAt   = "started_at"
        case finishedAt  = "finished_at"
        case findings
    }

    init(agent: String, requestType: String? = nil, state: JobPhaseState,
         startedAt: Date? = nil, finishedAt: Date? = nil, findings: Int? = nil) {
        self.agent       = agent
        self.requestType = requestType
        self.state       = state
        self.startedAt   = startedAt
        self.finishedAt  = finishedAt
        self.findings    = findings
    }

    init(from decoder: Decoder) throws {
        let c    = try decoder.container(keyedBy: CodingKeys.self)
        agent       = (try? c.decode(String.self, forKey: .agent))       ?? ""
        requestType = (try? c.decodeIfPresent(String.self, forKey: .requestType)) ?? nil
        let raw  = (try? c.decode(String.self, forKey: .state))          ?? ""
        state       = JobPhaseState(rawValue: raw)                        ?? .pending
        startedAt   = (try? c.decodeIfPresent(Date.self, forKey: .startedAt))  ?? nil
        finishedAt  = (try? c.decodeIfPresent(Date.self, forKey: .finishedAt)) ?? nil
        let rawFindings = (try? c.decodeIfPresent(Int.self, forKey: .findings)) ?? nil
        findings    = (rawFindings ?? 0) > 0 ? rawFindings : nil
    }
}

/// One cycle within a pipeline Mother job.
struct JobCycle: Decodable, Equatable {
    let cycle:  Int
    let phases: [JobPhase]

    init(cycle: Int, phases: [JobPhase]) {
        self.cycle  = cycle
        self.phases = phases
    }

    init(from decoder: Decoder) throws {
        let c  = try decoder.container(keyedBy: CodingKeys.self)
        cycle  = (try? c.decode(Int.self,         forKey: .cycle))  ?? 0
        phases = (try? c.decode([JobPhase].self,  forKey: .phases)) ?? []
    }

    enum CodingKeys: String, CodingKey { case cycle, phases }
}

// MARK: - Phase ribbon view model

/// One label+state token in the phase ribbon.
struct PhaseRibbonToken: Equatable {
    /// Display text, e.g. "redd✓", "cody⟳", "perri·", "ada✓(2)".
    let text:  String
    let state: JobPhaseState
}

/// Computed ribbon for a job's phase list, ready for the view to render.
struct PhaseRibbonModel {
    let tokens:     [PhaseRibbonToken]
    /// "cycle N" for pipeline jobs; nil for flat-phase standard jobs.
    let cycleLabel: String?
}

// MARK: - Mother

struct MotherStatus: Equatable {
    var running:   Int = 0
    var queued:    Int = 0
    var failed:    Int = 0
    var awaiting:  Int = 0
    var succeeded: Int = 0
    /// Jobs waiting on the operator: held (`gate_hold`, `review_hold`, an open decision) or with
    /// an unacknowledged decision / gates-incomplete flag. Each job counts once.
    var needsYou:  Int = 0
    /// Jobs with an unacknowledged `progress_stalled` flag.
    var stalled:   Int = 0
    /// Jobs with an unacknowledged `burn_ahead` flag.
    var burning:   Int = 0

    var isEmpty: Bool { running == 0 && queued == 0 && failed == 0 && awaiting == 0 }

    /// Parse the colon-delimited statusline cache: `"running:queued:failed:awaiting"`.
    static func parse(_ s: String) -> MotherStatus {
        let parts = s.trimmingCharacters(in: .whitespacesAndNewlines).split(separator: ":")
        func get(_ i: Int) -> Int { Int(parts.indices.contains(i) ? String(parts[i]) : "0") ?? 0 }
        return MotherStatus(running: get(0), queued: get(1), failed: get(2), awaiting: get(3))
    }

    /// Derive status counts directly from a live job list (broker-sourced).
    static func from(jobs: [MotherJob]) -> MotherStatus {
        var s = MotherStatus()
        for job in jobs {
            switch job.state {
            case "running":   s.running   += 1
            case "queued":    s.queued    += 1
            case "awaiting":  s.awaiting  += 1
            case "failed":    s.failed    += 1
            case "succeeded": s.succeeded += 1
            default: break
            }
            // A finished job needs nobody, whatever flags it still carries.
            guard !["succeeded", "failed", "cancelled"].contains(job.state) else { continue }
            let open = job.crew.attention.filter { !$0.acked }.map(\.reason)
            if open.contains(.progressStalled) { s.stalled += 1 }
            if open.contains(.burnAhead) { s.burning += 1 }
            let needsAnswer = open.contains { $0 != .progressStalled && $0 != .burnAhead }
            if job.holdSummary != nil || needsAnswer { s.needsYou += 1 }
        }
        return s
    }
}

/// Mother's `dep_wait` object: which dependency a queued job waits on, and why.
struct MotherDepWait: Equatable {
    let depId: String
    let blocked: Bool
    let reason: String
    let prURL: String?
}

struct MotherJob: Identifiable, Equatable {
    let id:              String
    let state:           String
    let repo:            String
    let isolation:       String
    let title:           String
    let createdAt:       Date?
    let startedAt:       Date?
    let finishedAt:      Date?
    let planPath:        String?
    let question:        String?
    let pausedReason:    String?
    let adherenceStatus: String?
    let currentTier:     String?
    // Wedge C — phase-progress ribbon (broker-fed; absent/empty on pre-Wedge-C jobs)
    var kind:   String?    = nil   // "pipeline" for multi-cycle jobs; nil for standard
    var phases: [JobPhase] = []    // flat phase list (standard jobs)
    var cycles: [JobCycle] = []    // per-cycle phases (pipeline jobs)
    /// Headless-crew data: gates, review wave, decision, attention, progress. Empty for a job with none.
    var crew:   MotherCrewState = MotherCrewState()
    /// The job's `origin.label` (`mother add --label`), when it has one; only the label is read.
    var originLabel: String? = nil
    /// Mother's `failure_reason` and `actual_cost_usd`, when the list read carries them (row line two).
    var failureReason: String? = nil
    var costUsd: Double? = nil
    /// Why a `ready`/`queued` job is waiting, from the job's `limiter.wait` (Mother's backpressure limiter).
    var limiterWait: MotherLimiter.Waiting? = nil
    /// Job ids this job depends on (`depends_on`), bounded and cleaned at decode.
    var dependsOn: [String] = []
    /// Mother's `dep_wait`: the first unsatisfied dependency, present only while `queued`.
    var depWait: MotherDepWait? = nil
    /// Mother's `status_line`: why the job is held or what it is running, as one bounded line
    /// (`MotherJobSlim.decodeStatusLine`). Nil from an older Mother, and after a state event moves the job
    /// on (the line was written for the old state; the next list or `query.get` brings the new one).
    var statusLine: String? = nil

    /// Apply a `progress_updated` overlay. A strictly older `updated_at` is ignored (events can
    /// arrive out of order, or after a `query.get` that already has a later one); a tie goes to
    /// the overlay that arrived last. Returns whether the job changed.
    @discardableResult
    mutating func applyProgress(_ incoming: MotherProgress) -> Bool {
        guard MotherJob.isNewer(incoming, than: crew.progress, orEqual: true), crew.progress != incoming else { return false }
        crew.progress = incoming
        return true
    }

    /// The job as a `query.get` read it, with the newer of the two progress overlays kept:
    /// a `progress_updated` event that raced the refresh must not be undone by it.
    func replacing(with refreshed: MotherJob) -> MotherJob {
        var out = refreshed
        // The origin label decides whether a notification may show the title: a read that
        // lacks it must not make a work-send job look ordinary.
        if out.originLabel == nil { out.originLabel = originLabel }
        if let mine = crew.progress, !MotherJob.isNewer(refreshed.crew.progress, than: mine) {
            out.crew.progress = mine
        }
        return out
    }

    /// `candidate` is newer than `stored`: no stored overlay, or a later `updated_at` (or an equal
    /// one, when `orEqual`). Without a timestamp on the candidate there is nothing to order by,
    /// so a stored overlay is kept.
    private static func isNewer(_ candidate: MotherProgress?, than stored: MotherProgress?, orEqual: Bool = false) -> Bool {
        guard let candidate else { return false }
        guard let stored else { return true }
        guard let new = parseISO(candidate.updatedAt) else { return false }
        guard let old = parseISO(stored.updatedAt) else { return true }
        return orEqual ? new >= old : new > old
    }

    private static let isoWithFraction: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()
    private static let isoWithoutFraction: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()

    private static func parseISO(_ s: String?) -> Date? {
        guard let s else { return nil }
        return isoWithFraction.date(from: s) ?? isoWithoutFraction.date(from: s)
    }

    /// The hold Mother put this job in (gates exhausted, review hold, open decision), if any.
    var holdSummary: MotherHoldSummary? { MotherHoldSummary.make(kitJob) }

    /// The job as NostromoKit's presentation models read it (progress line, hold summary, panel).
    var kitJob: NostromoKit.MotherJob {
        NostromoKit.MotherJob(id: id, state: state, title: title, repo: repo.isEmpty ? nil : repo,
                              question: question, originLabel: originLabel, crew: crew)
    }

    /// Computed ribbon model; nil when the job carries no phase data.
    var phaseRibbonModel: PhaseRibbonModel? {
        if !cycles.isEmpty {
            guard let current = cycles.last else { return nil }
            let tokens = current.phases.map { ribbonToken($0) }
            return PhaseRibbonModel(tokens: tokens, cycleLabel: "cycle \(current.cycle)")
        } else if !phases.isEmpty {
            return PhaseRibbonModel(tokens: phases.map { ribbonToken($0) }, cycleLabel: nil)
        }
        return nil
    }

    private func ribbonToken(_ phase: JobPhase) -> PhaseRibbonToken {
        let mark: String
        switch phase.state {
        case .completed: mark = "✓"
        case .running:   mark = "⟳"
        case .pending:   mark = "·"
        }
        let text: String
        if let f = phase.findings, f > 0 {
            text = "\(phase.agent)\(mark)(\(f))"
        } else {
            text = "\(phase.agent)\(mark)"
        }
        return PhaseRibbonToken(text: text, state: phase.state)
    }
}

/// Slim decoder for `mother list --format json` output. The CLI shape has
/// ISO8601 timestamps with fractional seconds; we parse them manually.
struct MotherJobSlim: Decodable {
    let id:              String
    let state:           String
    let repo:            String
    let isolation:       String
    let title:           String
    let createdAt:       String?
    let startedAt:       String?
    let finishedAt:      String?
    let planPath:        String?
    let question:        String?
    let pausedReason:    String?
    let adherenceStatus: String?
    let currentTier:     String?
    // Wedge C — decoded defensively: nil when absent (pre-Wedge-C jobs)
    let kind:            String?
    let phases:          [JobPhase]?   // nil → empty array in toMotherJob()
    let cycles:          [JobCycle]?   // nil → empty array in toMotherJob()
    /// Gates, review wave, decision, attention, progress — each key read leniently,
    /// so a malformed one never costs the job (`MotherCrewState(jobDecoder:)`).
    let crew:            MotherCrewState
    /// `origin.label`; the rest of `origin` is not read.
    let originLabel:     String?
    let failureReason:   String?
    let costUsd:         Double?
    let limiterWait:     MotherLimiter.Waiting?
    let dependsOn:       [String]
    let depWait:         MotherDepWait?
    let statusLine:      String?

    private struct Origin: Decodable { let label: String? }

    /// The job's `limiter` object; only `wait` is read, through the Kit's lenient decoder.
    private struct LimiterField: Decodable {
        let wait: MotherLimiter.Waiting?
        private enum Keys: String, CodingKey { case wait }
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: Keys.self)
            let raw = try? c.decodeIfPresent(WireValue.self, forKey: .wait)
            wait = MotherLimiter.decodeWait(raw?.value)
        }
    }

    /// Removes control characters, trims, and bounds to `limit` characters.
    private static func clean(_ s: String, limit: Int) -> String {
        let scalars = s.unicodeScalars.filter { !CharacterSet.controlCharacters.contains($0) }
        var out = String(String.UnicodeScalarView(scalars)).trimmingCharacters(in: .whitespacesAndNewlines)
        if out.count > limit { out = String(out.prefix(limit)) }
        return out
    }

    static func decodeDependsOn(_ raw: Any?) -> [String] {
        guard let arr = raw as? [Any] else { return [] }
        var out: [String] = []
        for case let s as String in arr {
            let id = clean(s, limit: 64)
            if id.isEmpty || out.contains(id) { continue }
            out.append(id)
            if out.count >= 50 { break }
        }
        return out
    }

    /// Longest `status_line` kept (the daemon's cap); one line, no control or invisible characters.
    static let statusLineLimit = 160

    /// Mother's `status_line` as one bounded line; nil when it is not a string or nothing printable is left.
    /// Another program wrote it, so a wrong type never costs the job.
    static func decodeStatusLine(_ raw: Any?) -> String? {
        guard let text = raw as? String else { return nil }
        let line = FoldTextSanitizer.sanitizeInline(text).trimmingCharacters(in: .whitespacesAndNewlines)
        if line.isEmpty { return nil }
        return line.count > statusLineLimit ? String(line.prefix(statusLineLimit - 1)) + "…" : line
    }

    static func decodeDepWait(_ raw: Any?) -> MotherDepWait? {
        guard let o = raw as? [String: Any], let idRaw = o["dep_id"] as? String else { return nil }
        let id = clean(idRaw, limit: 64)
        if id.isEmpty { return nil }
        let reason = (o["reason"] as? String).map { clean($0, limit: 64) } ?? ""
        let url = (o["pr_url"] as? String).map { clean($0, limit: 300) } ?? ""
        return MotherDepWait(depId: id, blocked: (o["status"] as? String) == "blocked",
                             reason: reason, prURL: url.isEmpty ? nil : url)
    }

    /// Any JSON value, as `JSONSerialization` would have given it.
    private struct WireValue: Decodable {
        let value: Any
        init(from decoder: Decoder) throws {
            let c = try decoder.singleValueContainer()
            if let b = try? c.decode(Bool.self) { value = b }
            else if let i = try? c.decode(Int.self) { value = i }
            else if let d = try? c.decode(Double.self) { value = d }
            else if let s = try? c.decode(String.self) { value = s }
            else if let a = try? c.decode([WireValue].self) { value = a.map(\.value) }
            else if let o = try? c.decode([String: WireValue].self) { value = o.mapValues(\.value) }
            else { value = NSNull() }
        }
    }

    enum CodingKeys: String, CodingKey {
        case id, state, repo, isolation, title, question, kind, phases, cycles, origin, limiter
        case dependsOn       = "depends_on"
        case depWait         = "dep_wait"
        case statusLine      = "status_line"
        case createdAt       = "created_at"
        case startedAt       = "started_at"
        case finishedAt      = "finished_at"
        case planPath        = "plan_path"
        case pausedReason    = "paused_reason"
        case adherenceStatus = "adherence_status"
        case currentTier     = "current_tier"
        case failureReason   = "failure_reason"
        case costUsd         = "actual_cost_usd"
    }

    /// Every pre-crew field decodes exactly as the synthesized `Decodable` did (a required
    /// key that is missing or the wrong type throws; an optional one that is wrong throws
    /// too); `crew` is added on top and cannot fail.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id              = try c.decode(String.self, forKey: .id)
        state           = try c.decode(String.self, forKey: .state)
        repo            = try c.decode(String.self, forKey: .repo)
        isolation       = try c.decode(String.self, forKey: .isolation)
        title           = FoldTextSanitizer.sanitizeInline(try c.decode(String.self, forKey: .title))
        createdAt       = try c.decodeIfPresent(String.self, forKey: .createdAt)
        startedAt       = try c.decodeIfPresent(String.self, forKey: .startedAt)
        finishedAt      = try c.decodeIfPresent(String.self, forKey: .finishedAt)
        planPath        = try c.decodeIfPresent(String.self, forKey: .planPath)
        question        = try c.decodeIfPresent(String.self, forKey: .question)
        pausedReason    = try c.decodeIfPresent(String.self, forKey: .pausedReason)
        adherenceStatus = try c.decodeIfPresent(String.self, forKey: .adherenceStatus)
        currentTier     = try c.decodeIfPresent(String.self, forKey: .currentTier)
        kind            = try c.decodeIfPresent(String.self, forKey: .kind)
        phases          = try c.decodeIfPresent([JobPhase].self, forKey: .phases)
        cycles          = try c.decodeIfPresent([JobCycle].self, forKey: .cycles)
        crew            = (try? MotherCrewState(jobDecoder: decoder)) ?? MotherCrewState()
        originLabel     = (try? c.decodeIfPresent(Origin.self, forKey: .origin))?.label
        // Display-only extras: a wrong type never costs the job.
        failureReason   = (try? c.decodeIfPresent(String.self, forKey: .failureReason)) ?? nil
        costUsd         = (try? c.decodeIfPresent(Double.self, forKey: .costUsd)) ?? nil
        limiterWait     = ((try? c.decodeIfPresent(LimiterField.self, forKey: .limiter)) ?? nil)?.wait
        dependsOn       = Self.decodeDependsOn((try? c.decodeIfPresent(WireValue.self, forKey: .dependsOn))??.value)
        depWait         = Self.decodeDepWait((try? c.decodeIfPresent(WireValue.self, forKey: .depWait))??.value)
        statusLine      = Self.decodeStatusLine((try? c.decodeIfPresent(WireValue.self, forKey: .statusLine))??.value)
    }

    private static let fmtFrac: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()
    private static let fmtBasic: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()
    private static func parseDate(_ s: String?) -> Date? {
        guard let s else { return nil }
        return fmtFrac.date(from: s) ?? fmtBasic.date(from: s)
    }

    func toMotherJob() -> MotherJob {
        MotherJob(id: id, state: state, repo: repo, isolation: isolation,
                  title: title,
                  createdAt:       Self.parseDate(createdAt),
                  startedAt:       Self.parseDate(startedAt),
                  finishedAt:      Self.parseDate(finishedAt),
                  planPath:        planPath,
                  question:        question,
                  pausedReason:    pausedReason,
                  adherenceStatus: adherenceStatus,
                  currentTier:     currentTier,
                  kind:            kind,
                  phases:          phases ?? [],
                  cycles:          cycles ?? [],
                  crew:            crew,
                  originLabel:     originLabel,
                  failureReason:   failureReason,
                  costUsd:         costUsd,
                  limiterWait:     limiterWait,
                  dependsOn:       dependsOn,
                  depWait:         depWait,
                  statusLine:      statusLine)
    }
}

// MARK: - Perri PR queue

/// Rolled-up CI state for a PR row or individual check.
/// Raw values match the Rust `CiState` serde encoding (`lowercase`).
enum CiState: String, Codable {
    case unknown, pending, success, failure

    /// Tolerant decode: any unknown or missing string maps to `.unknown`.
    static func from(ciStateString s: String?) -> CiState {
        guard let s else { return .unknown }
        return CiState(rawValue: s.lowercased()) ?? .unknown
    }
}

/// One item from the perri queue cache.
struct PRQueueItem: Identifiable, Encodable, Equatable {
    var id: String { "\(repo)#\(number)" }
    let repo:        String
    let number:      Int
    let title:       String
    let author:      String
    /// "requested" | "needs_review" | "changes_req"
    let bucket:      String
    let newActivity: Bool
    let url:         String
    /// Rolled-up CI state — defaults to `.unknown` when absent from the cache.
    let ciState:     CiState
    /// HEAD commit SHA — used by the GUI to validate its detail cache.
    let headSha:     String
    /// Jira ticket keys the daemon detected for this PR (title, branch, body);
    /// empty when none or when no Jira site is configured.
    var tickets:     [String] = []

    enum CodingKeys: String, CodingKey {
        case repo, number, title, author, bucket, url, tickets
        case newActivity = "new_activity"
        case ciState     = "ci_state"
        case headSha     = "head_sha"
    }
}

/// A single CI check-run result decoded from the PR detail JSON.
struct CiCheck: Decodable, Identifiable {
    var id: String { name }
    let name:   String
    let state:  CiState
    /// Truncated failure log; nil unless the check is failing.
    let detail: String?

    enum CodingKeys: String, CodingKey { case name, state, detail }

    init(from d: Decoder) throws {
        let c  = try d.container(keyedBy: CodingKeys.self)
        name   = (try? c.decode(String.self, forKey: .name)) ?? ""
        let s  = try? c.decode(String.self, forKey: .state)
        state  = CiState.from(ciStateString: s)
        detail = try? c.decodeIfPresent(String.self, forKey: .detail)
    }
}

/// Full PR detail decoded from a per-PR cache file or the `PerriState` wire
/// frame's `current`. Field names are mapped from Rust's snake_case via
/// `CodingKeys`.
///
/// Not from `current-pr-detail.json` — that file is gone (W7): one file cannot
/// describe N focuses' PRs, so the daemon stopped writing it and the FSEvents
/// watcher that read it has been removed.
struct PRDetail: Decodable {
    let prNumber:     Int?
    let repo:         String
    let title:        String
    let author:       String
    let url:          String
    let diff:         String
    let diffTooLarge: Bool
    let ciChecks:     [CiCheck]
    let additions:    Int
    let deletions:    Int
    let changedFiles: Int
    let headSha:      String
    let error:        String?

    enum CodingKeys: String, CodingKey {
        case prNumber    = "pr_number"
        case repo, title, author, url, diff
        case diffTooLarge = "diff_too_large"
        case ciChecks     = "ci_checks"
        case additions, deletions
        case changedFiles = "changed_files"
        case headSha      = "head_sha"
        case error
    }

    init(from d: Decoder) throws {
        let c        = try d.container(keyedBy: CodingKeys.self)
        prNumber     = try? c.decodeIfPresent(Int.self,      forKey: .prNumber)
        repo         = (try? c.decode(String.self,           forKey: .repo))         ?? ""
        title        = (try? c.decode(String.self,           forKey: .title))        ?? ""
        author       = (try? c.decode(String.self,           forKey: .author))       ?? ""
        url          = (try? c.decode(String.self,           forKey: .url))          ?? ""
        diff         = (try? c.decode(String.self,           forKey: .diff))         ?? ""
        diffTooLarge = (try? c.decode(Bool.self,             forKey: .diffTooLarge)) ?? false
        ciChecks     = (try? c.decode([CiCheck].self,        forKey: .ciChecks))     ?? []
        additions    = (try? c.decode(Int.self,              forKey: .additions))    ?? 0
        deletions    = (try? c.decode(Int.self,              forKey: .deletions))    ?? 0
        changedFiles = (try? c.decode(Int.self,              forKey: .changedFiles)) ?? 0
        headSha      = (try? c.decode(String.self,           forKey: .headSha))      ?? ""
        error        = try? c.decodeIfPresent(String.self,   forKey: .error)
    }
}

extension PRDetail: Equatable {
    /// Field by field (`CiCheck` is not `Equatable` in the app target), so the store can tell a
    /// `perri_state` frame that changed nothing from one that did.
    /// Hand-written: a field added to `PRDetail` must be added here too, or a change to it is never seen.
    static func == (l: PRDetail, r: PRDetail) -> Bool {
        guard l.prNumber == r.prNumber, l.repo == r.repo, l.title == r.title, l.author == r.author else { return false }
        guard l.url == r.url, l.diffTooLarge == r.diffTooLarge, l.headSha == r.headSha, l.error == r.error else { return false }
        guard l.additions == r.additions, l.deletions == r.deletions, l.changedFiles == r.changedFiles else { return false }
        guard l.ciChecks.count == r.ciChecks.count else { return false }
        for (a, b) in zip(l.ciChecks, r.ciChecks) where a.name != b.name || a.state != b.state || a.detail != b.detail {
            return false
        }
        return l.diff == r.diff
    }
}

// MARK: - Teri todos (macOS-local decode types; separate from NostromoKit wire types)

/// macOS-local mirror of `TeriTodo` in `src/data/teri_todos.rs`.
/// Decoded from the `teri_state` daemon message.  Separate from NostromoKit's
/// wire type so macOS does not depend on NostromoKit for decoding.
struct TeriTodo: Decodable, Identifiable {
    let id:       Int
    let title:    String
    let status:   String          // "open" | "in_progress" | "blocked"
    let priority: Int             // 1...5
    let dueDate:  String?         // ISO date string (yyyy-MM-dd)
    let jiraKey:  String?

    enum CodingKeys: String, CodingKey {
        case id, title, status, priority
        case dueDate  = "due_date"
        case jiraKey  = "jira_key"
    }
}

/// macOS-local mirror of `TeriTodosSnapshot` in `src/data/teri_todos.rs`.
struct TeriTodosSnapshot: Decodable {
    let generatedAt: String?
    let items:       [TeriTodo]
    let stale:       Bool
    let error:       String?
    /// True when Teri has no database yet: an empty state, not a failure.
    /// Absent from an older daemon's frame (decodes as `false`).
    let notConfigured: Bool

    enum CodingKeys: String, CodingKey {
        case generatedAt   = "generated_at"
        case notConfigured = "not_configured"
        case items, stale, error
    }

    init(from d: Decoder) throws {
        let c    = try d.container(keyedBy: CodingKeys.self)
        generatedAt = try? c.decodeIfPresent(String.self,  forKey: .generatedAt)
        items       = (try? c.decode([TeriTodo].self,      forKey: .items))  ?? []
        stale       = (try? c.decode(Bool.self,            forKey: .stale))  ?? false
        error       = try? c.decodeIfPresent(String.self,  forKey: .error)
        notConfigured = (try? c.decode(Bool.self,          forKey: .notConfigured)) ?? false
    }
}

// MARK: - Activity

/// One entry in an agent's ambient activity stream, as broadcast by the
/// daemon (`"type":"activity"` messages) — see `NostromodClient.decode(type_:json:raw:)`.
///
/// `agentId`/`agentType`/`parentAgentId` describe subagent attribution:
/// `agentId == nil` means the event belongs to the focus's main agent;
/// otherwise it belongs to the named subagent, and `parentAgentId` names
/// whichever agent spawned it. `seq` is a per-stream, daemon-assigned
/// monotonic counter used to detect gaps in delivery (see
/// `ActivityStreamModel.ingest(_:)`).
struct ActivityEvent: Decodable {
    let ts:             Date
    let agent:          String
    let kind:           String     // "tool_use" | "subagent_start" | "subagent_stop" | "session_start"
    let summary:        String
    let focusTag:       String?
    let sessionId:      String?
    let agentId:        String?    // nil ⇒ the main agent, not a subagent
    let agentType:      String?    // the subagent's name, when agentId is set
    let parentAgentId:  String?
    let toolName:       String?
    let toolUseId:      String?
    let cwd:            String?
    let seq:            UInt64?    // daemon-assigned per-stream sequence number

    enum CodingKeys: String, CodingKey {
        case ts, agent, kind, summary
        case focusTag      = "focus_tag"
        case sessionId     = "session_id"
        case agentId       = "agent_id"
        case agentType     = "agent_type"
        case parentAgentId = "parent_agent_id"
        case toolName      = "tool_name"
        case toolUseId     = "tool_use_id"
        case cwd
        case seq
    }
}

// MARK: - Budget posture

enum BudgetPosture: String {
    // Legacy vocabulary
    case flush, normal, elevated, conservative, critical
    // Current Bishop vocabulary
    case pumpTheBrakes     = "pump the brakes"
    case easeUp            = "ease up"
    case cruise
    case push
    case putTheHammerDown  = "put the hammer down"

    static func from(string s: String) -> BudgetPosture? {
        BudgetPosture(rawValue: s.lowercased())
    }

    /// Display chip label — empty string means hidden (Normal/Cruise).
    var chipLabel: String {
        switch self {
        case .putTheHammerDown:         return "Put the hammer down"
        case .flush:                    return "Flush"
        case .normal, .cruise:          return ""
        case .elevated, .push:          return "Push"
        case .easeUp:                   return "Ease up"
        // Legacy `conservative` is what Mother maps to Pump the brakes; Ease up is advisory only.
        case .conservative, .pumpTheBrakes: return "Pump the brakes"
        case .critical:                 return "Critical"
        }
    }

    var isHidden: Bool { chipLabel.isEmpty }
}

// MARK: - Agent spend (from budget-posture.json agents map)

/// Raw token counts for one Mother-attributable agent, from the `agents` map in
/// `budget-posture.json`.  All four fields are in raw tokens — NOT percentages.
struct AgentSpend {
    let tokensIn5h:  Int
    let tokensOut5h: Int
    let tokensIn7d:  Int
    let tokensOut7d: Int

    /// Combined input+output for the given window key ("5h" or "7d").
    func total(for window: String) -> Int {
        switch window {
        case "5h": return tokensIn5h  + tokensOut5h
        case "7d": return tokensIn7d  + tokensOut7d
        default:   return 0
        }
    }
}

// MARK: - Posture threshold events (from budget-posture.events.jsonl)

/// Severity tier for a posture threshold crossing.
/// UI rendering (colors, icons) is in ToastBannerView+Severity.swift.
enum ToastSeverity {
    case info, warning, alert
}

/// One parsed line from `budget-posture.events.jsonl`.
struct PostureThresholdEvent {
    let ts:               Date
    /// "five_hour" | "seven_day" | "account"
    let window:           String
    /// "pace_warning" | "pace_critical" | "pace_recovered" | "overage_started" | "exhaustion_imminent"
    let trigger:          String
    let pace:             Float?
    let minutesRemaining: Int?

    var severity: ToastSeverity {
        switch trigger {
        case "pace_recovered":                                         return .info
        case "pace_warning":                                           return .warning
        case "pace_critical", "overage_started", "exhaustion_imminent": return .alert
        default:                                                       return .warning
        }
    }

    var toastMessage: String {
        let win: String
        switch window {
        case "five_hour": win = "5h"
        case "seven_day": win = "7d"
        case "account":   win = "account"
        default:          win = window
        }
        let paceStr = pace.map { String(format: " (%.1fx)", $0) } ?? ""
        switch trigger {
        case "pace_warning":
            return "Budget pace elevated — \(win) window\(paceStr)"
        case "pace_critical":
            return "Budget pace critical — \(win) window\(paceStr)"
        case "pace_recovered":
            return "Budget pace recovered — \(win) window"
        case "overage_started":
            return "Budget overage started (\(win))"
        case "exhaustion_imminent":
            if let m = minutesRemaining {
                return "Budget exhaustion imminent — \(m)m remaining"
            }
            return "Budget exhaustion imminent"
        default:
            return "Budget alert: \(trigger) (\(win))"
        }
    }
}

// MARK: - Window pace (from budget-posture.json)

struct WindowPace {
    let usedPct:       Float
    let elapsedPct:    Float
    let pace:          Float
    /// Smoothed pace from bishop's rolling average — more stable than instant pace,
    /// and crucially not capped when used_pct hits 100 (unlike `pace` which is
    /// derived from capped used_pct). Use this to locate the exhaustion boundary
    /// on the bar when usedPct >= 100.
    let paceSmoothed:  Float?
    let resetsAt:      TimeInterval
    let level:         String
}

struct PostureSnapshot {
    let posture:        BudgetPosture
    let fiveHour:       WindowPace?
    let sevenDay:       WindowPace?
    let sonnetSevenDay: WindowPace?
    /// Per-model weekly quotas from bishop's `scoped[]` (e.g. Fable), in order.
    let scoped:         [(label: String, window: WindowPace)]
    /// Mother-attributable agents from the `agents` map.  Empty when absent.
    let agents:         [String: AgentSpend]
    /// Bishop's `stale_input` flag: its inputs are stale, so window numbers can't be trusted.
    var staleInput:     Bool = false
    /// When Bishop wrote this snapshot (epoch seconds): the file's own `ts`, else its mtime.
    /// nil means unknown, which is treated as stale.
    var writtenAt:      TimeInterval? = nil

    /// Bishop refreshes every 60 s; anything older than this is from a dead Bishop.
    static let staleAfter: TimeInterval = 300

    func isStale(now: TimeInterval) -> Bool {
        guard let writtenAt else { return true }
        return now - writtenAt > Self.staleAfter
    }

    /// One 5h/7d window as shown on the status bar.
    struct StatusWindow: Equatable {
        let label:     String
        let pct:       Int
        let remaining: String
    }

    /// 5h/7d windows for the status bar. Empty when Bishop's inputs are stale or
    /// the snapshot itself is older than `staleAfter`; a window is omitted when
    /// absent or already reset. The real used percentage is shown (not capped),
    /// floored so 99.6% never reads as 100%.
    func statusWindows(now: TimeInterval) -> [StatusWindow] {
        guard !staleInput, !isStale(now: now) else { return [] }
        return [("5h", fiveHour), ("7d", sevenDay)].compactMap { label, w in
            guard let w, w.resetsAt > now else { return nil }
            return StatusWindow(label: label, pct: Int(w.usedPct.rounded(.down)),
                                remaining: Theme.formatReset(w.resetsAt - now))
        }
    }

    /// Each agent's share of the Mother-attributed token total for the given window
    /// ("5h" or "7d"), sorted largest-first.
    ///
    /// ⚠️  These fractions sum to 1.0 across **attributed** usage only.
    /// Non-Mother (interactive, unattributed) usage is NOT included.
    /// Never display these as "% of the full window budget".
    func attributedShares(for window: String) -> [(name: String, fraction: Float)] {
        let totals = agents.mapValues { $0.total(for: window) }
        let sum = totals.values.reduce(0, +)
        guard sum > 0 else { return [] }
        return totals
            .sorted { $0.value > $1.value }
            .map { (name: $0.key, fraction: Float($0.value) / Float(sum)) }
    }

    static func load() -> PostureSnapshot? {
        let home = NostromoHome.userHome
        let url  = home.appendingPathComponent(".claude/budget-posture.json")
        guard let data = try? Data(contentsOf: url),
              let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        else { return nil }
        let mtime = (try? FileManager.default.attributesOfItem(atPath: url.path)[.modificationDate]) as? Date
        return parse(json: json, fileModified: mtime)
    }

    /// Parses a decoded budget-posture.json. `fileModified` is the fallback when `ts` is missing.
    static func parse(json: [String: Any], fileModified: Date?) -> PostureSnapshot? {
        guard let ps = json["posture"] as? String,
              let posture = BudgetPosture.from(string: ps)
        else { return nil }

        return PostureSnapshot(
            posture:        posture,
            fiveHour:       parseWindowPace(json["five_hour"]),
            sevenDay:       parseWindowPace(json["seven_day"]),
            sonnetSevenDay: parseSonnetWindow(json["models"], elapsedPct: parseWindowPace(json["seven_day"])?.elapsedPct),
            scoped:         parseScoped(json["scoped"]),
            agents:         parseAgents(json["agents"]),
            staleInput:     (json["stale_input"] as? Bool) ?? false,
            writtenAt:      parseTimestamp(json["ts"]) ?? fileModified?.timeIntervalSince1970
        )
    }

    static func parseTimestamp(_ raw: Any?) -> TimeInterval? {
        guard let str = raw as? String else { return nil }
        let plain = ISO8601DateFormatter()
        if let d = plain.date(from: str) { return d.timeIntervalSince1970 }
        let frac = ISO8601DateFormatter()
        frac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return frac.date(from: str)?.timeIntervalSince1970
    }

    /// Parses bishop's `scoped[]`: `[{model, used_pct, elapsed_pct, pace?, resets_at?, severity}]`.
    /// The row label is the model name's first letter (matches "S" for Sonnet).
    static func parseScoped(_ v: Any?) -> [(label: String, window: WindowPace)] {
        guard let arr = v as? [[String: Any]] else { return [] }
        return arr.compactMap { d in
            guard let model = d["model"] as? String, let first = model.first,
                  let used = (d["used_pct"] as? NSNumber).map({ Float($0.doubleValue) }),
                  let elapsed = (d["elapsed_pct"] as? NSNumber).map({ Float($0.doubleValue) })
            else { return nil }
            let pace: Float = (d["pace"] as? NSNumber).map({ Float($0.doubleValue) })
                              ?? (elapsed > 0 ? used / elapsed : 0)
            let resets = (d["resets_at"] as? NSNumber).map { TimeInterval($0.doubleValue) } ?? 0
            return (String(first).uppercased(),
                    WindowPace(usedPct: used, elapsedPct: elapsed, pace: pace, paceSmoothed: nil,
                               resetsAt: resets, level: d["severity"] as? String ?? "normal"))
        }
    }

    private static func parseWindowPace(_ v: Any?) -> WindowPace? {
        guard let d = v as? [String: Any] else { return nil }
        guard let used    = (d["used_pct"]    as? NSNumber).map({ Float($0.doubleValue) }),
              let elapsed = (d["elapsed_pct"] as? NSNumber).map({ Float($0.doubleValue) })
        else { return nil }
        // `resets_at` is null while a window hasn't started (e.g. idle 5h).
        let resets = (d["resets_at"] as? NSNumber).map({ TimeInterval($0.doubleValue) }) ?? 0
        // bishop omits pace when the window is too new; compute from used/elapsed.
        let pace: Float = (d["pace"] as? NSNumber).map({ Float($0.doubleValue) })
                          ?? (elapsed > 0 ? used / elapsed : 0)
        let paceSmoothed = (d["pace_smoothed"] as? NSNumber).map { Float($0.doubleValue) }
        return WindowPace(usedPct: used, elapsedPct: elapsed, pace: pace,
                          paceSmoothed: paceSmoothed,
                          resetsAt: resets, level: d["level"] as? String ?? "normal")
    }

    private static func parseAgents(_ v: Any?) -> [String: AgentSpend] {
        guard let raw = v as? [String: [String: Any]] else { return [:] }
        return raw.compactMapValues { d in
            let ti5h = (d["tokens_in_5h"]  as? NSNumber)?.intValue ?? 0
            let to5h = (d["tokens_out_5h"] as? NSNumber)?.intValue ?? 0
            let ti7d = (d["tokens_in_7d"]  as? NSNumber)?.intValue ?? 0
            let to7d = (d["tokens_out_7d"] as? NSNumber)?.intValue ?? 0
            return AgentSpend(tokensIn5h: ti5h, tokensOut5h: to5h,
                              tokensIn7d: ti7d, tokensOut7d: to7d)
        }
    }

    private static func parseSonnetWindow(_ models: Any?, elapsedPct: Float?) -> WindowPace? {
        guard let m = models as? [String: Any],
              let s = m["sonnet"] as? [String: Any],
              let used   = (s["used_pct"]  as? NSNumber).map({ Float($0.doubleValue) }),
              let resets = (s["resets_at"] as? NSNumber).map({ TimeInterval($0.doubleValue) }),
              let elapsed = elapsedPct
        else { return nil }
        let pace: Float = elapsed > 0 ? used / elapsed : 0
        return WindowPace(usedPct: used, elapsedPct: elapsed, pace: pace,
                          paceSmoothed: nil,
                          resetsAt: resets, level: s["status"] as? String ?? "normal")
    }
}

// MARK: - Fred wire types (macOS-local; mirrors NostromoKit but not linked here)

/// Mirrors `DeviceFlowPrompt` in `src/data/graph_client.rs`.
struct DeviceFlowPrompt: Decodable {
    let verificationUri: String
    let userCode:        String
    let expiresAt:       Date
    /// "device_code" (Microsoft: show the URL and the code) or "browser"
    /// (Microsoft or Google loopback: open the URL, no code). Older daemons omit it.
    let kind:            String
    /// The configured account label, in multi-account mode.
    let account:         String?
    /// "microsoft" or "google", when the daemon says.
    let provider:        String?
    /// Why the last sign-in failed, in plain English. Older daemons omit it.
    let notice:          String?

    var isBrowserSignIn: Bool { kind == "browser" }
    /// A Microsoft device-code prompt (URL + code). Anything else that is not a browser sign-in
    /// (an unknown `kind`, or a Google prompt claiming to be a device code) is not rendered as one.
    var isDeviceCodeSignIn: Bool { kind == "device_code" && provider != "google" }

    enum CodingKeys: String, CodingKey {
        case verificationUri = "verification_uri"
        case userCode        = "user_code"
        case expiresAt       = "expires_at"
        case kind
        case account
        case provider
        case notice
    }

    init(from decoder: Decoder) throws {
        let c           = try decoder.container(keyedBy: CodingKeys.self)
        verificationUri = try c.decode(String.self, forKey: .verificationUri)
        userCode        = try c.decode(String.self, forKey: .userCode)
        expiresAt       = try c.decode(Date.self,   forKey: .expiresAt)
        kind            = try c.decodeIfPresent(String.self, forKey: .kind) ?? "device_code"
        account         = try c.decodeIfPresent(String.self, forKey: .account)
        provider        = try c.decodeIfPresent(String.self, forKey: .provider)
        notice          = try c.decodeIfPresent(String.self, forKey: .notice)
    }
}

/// Mirrors `MailboxItem` in `src/data/fred_mailbox.rs`.
struct MailboxItem: Decodable, Identifiable {
    /// Provider message id (`<label>:<native id>` in multi-account mode);
    /// synthesised from the content for the legacy bash source.
    let id:         String
    let from:       String
    let subject:    String
    let receivedAt: Date?
    let vip:        Bool
    let isInvite:   Bool
    let isRead:     Bool
    /// Opens the message in the provider's web client (Outlook or Gmail).
    let webLink:    String?
    /// The configured account label the message came from, in multi-account mode.
    let account:    String?
    /// Only Microsoft mail with a provider id can be archived. The wire has no field for it,
    /// so a Gmail `webLink` marks Google mail.
    let canArchive: Bool

    enum CodingKeys: String, CodingKey {
        case id
        case from
        case subject
        case receivedAt = "received_at"
        case vip
        case isInvite   = "is_invite"
        case isRead     = "is_read"
        case webLink    = "web_link"
        case account
    }

    init(from decoder: Decoder) throws {
        let c      = try decoder.container(keyedBy: CodingKeys.self)
        from       = try c.decode(String.self, forKey: .from)
        subject    = try c.decode(String.self, forKey: .subject)
        receivedAt = try c.decodeIfPresent(Date.self, forKey: .receivedAt)
        vip        = try c.decodeIfPresent(Bool.self, forKey: .vip)      ?? false
        isInvite   = try c.decodeIfPresent(Bool.self, forKey: .isInvite) ?? false
        isRead     = try c.decodeIfPresent(Bool.self, forKey: .isRead)   ?? false
        webLink    = try c.decodeIfPresent(String.self, forKey: .webLink)
        account    = try c.decodeIfPresent(String.self, forKey: .account)
        let wireId = try c.decodeIfPresent(String.self, forKey: .id) ?? ""
        id = wireId.isEmpty ? "\(from)|\(subject)|\(receivedAt?.timeIntervalSince1970 ?? 0)" : wireId
        let host = webLink.flatMap { URL(string: $0)?.host?.lowercased() }
        canArchive = !wireId.isEmpty && host != FredWebLink.gmailHost
    }
}

/// Mirrors `FredArchiveConsentState` in `src/data/fred_write_consent.rs`.
struct FredArchiveConsentState: Decodable {
    enum Status: String, Decodable {
        case granted
        case needsConsent          = "needs_consent"
        case declined
        case adminApprovalRequired = "admin_approval_required"
        case off
        /// A status this build does not know.
        case unrecognized

        init(from decoder: Decoder) throws {
            let raw = try decoder.singleValueContainer().decode(String.self)
            self = Status(rawValue: raw) ?? .unrecognized
        }
    }

    let status: Status
    /// Set while a write sign-in waits for the user. Unrelated to the mailbox's `authPrompt`.
    let prompt: DeviceFlowPrompt?
    /// Why the status is what it is, in plain English and safe to show.
    let message: String?

    static func capability(_ state: FredArchiveConsentState?) -> FredArchiveCapability {
        guard let state else { return .unsupported }
        switch state.status {
        case .granted:               return .on
        case .needsConsent:          return state.prompt == nil ? .off : .signingIn
        case .declined:              return .failed
        case .adminApprovalRequired: return .adminApprovalRequired
        case .off:                   return .off
        case .unrecognized:          return .unsupported
        }
    }
}

/// Mirrors `MailboxSnapshot` in `src/data/fred_mailbox.rs`.
struct MailboxSnapshot: Decodable {
    let generatedAt:  Date?
    private(set) var unreadCount: Int
    private(set) var items:       [MailboxItem]
    let stale:        Bool
    let error:        String?
    let authPrompt:   DeviceFlowPrompt?
    /// What the pane should show. Never `.fresh`/`.empty` after a failed fetch.
    /// Derived from the other fields when an older daemon omits it.
    private(set) var state: SourceState
    /// Last successful fetch.
    let updatedAt:    Date?
    /// When `state` is `.rateLimited`: when the daemon will ask the provider again.
    let retryAt:      Date?
    /// Permission to archive mail. Nil from an older daemon or if malformed.
    let archive:      FredArchiveConsentState?

    enum CodingKeys: String, CodingKey {
        case generatedAt = "generated_at"
        case unreadCount = "unread_count"
        case items
        case stale
        case error
        case authPrompt  = "auth_prompt"
        case state
        case updatedAt   = "updated_at"
        case retryAt     = "retry_at"
        case archive
    }

    init(from decoder: Decoder) throws {
        let c       = try decoder.container(keyedBy: CodingKeys.self)
        generatedAt = try c.decodeIfPresent(Date.self,              forKey: .generatedAt)
        unreadCount = try c.decodeIfPresent(Int.self,               forKey: .unreadCount) ?? 0
        items       = try c.decodeIfPresent([MailboxItem].self,     forKey: .items)       ?? []
        stale       = try c.decodeIfPresent(Bool.self,              forKey: .stale)       ?? false
        error       = try c.decodeIfPresent(String.self,            forKey: .error)
        authPrompt  = try c.decodeIfPresent(DeviceFlowPrompt.self,  forKey: .authPrompt)
        updatedAt   = try c.decodeIfPresent(Date.self,              forKey: .updatedAt)
        retryAt     = try c.decodeIfPresent(Date.self,              forKey: .retryAt)
        archive     = try? c.decodeIfPresent(FredArchiveConsentState.self, forKey: .archive)
        if let wire = try c.decodeIfPresent(SourceState.self, forKey: .state) {
            state = wire
        } else if authPrompt != nil {
            state = .unauthenticated
        } else if stale {
            state = .stale
        } else if error != nil {
            state = .error
        } else {
            state = items.isEmpty && unreadCount == 0 ? .empty : .fresh
        }
    }

    /// The snapshot with `item` put back, for when a disconnect loses the outcome of its archive.
    /// Unchanged if the item is already listed. Position is left to the view, which sorts.
    func restoring(_ item: MailboxItem) -> MailboxSnapshot {
        guard !items.contains(where: { $0.id == item.id }) else { return self }
        var restored = self
        restored.items.append(item)
        if !item.isRead { restored.unreadCount += 1 }
        if restored.state == .empty { restored.state = .fresh }
        return restored
    }
}

/// Mirrors `CalendarEvent` in `src/data/fred_calendar.rs`.
struct CalendarEvent: Decodable, Identifiable {
    /// Provider event id (`<label>:<native id>` in multi-account mode);
    /// synthesised from the content for the legacy bash source.
    let id:               String
    let start:            Date?
    let end:              Date?
    let title:            String
    let status:           String
    let isNow:            Bool
    let webLink:          String?
    let location:         String?
    let onlineMeetingUrl: String?
    let organizer:        String?
    let isCancelled:      Bool
    /// Response in Graph vocabulary ("accepted", "tentativelyAccepted", ...);
    /// the daemon normalises Google's responses to the same words.
    let responseStatus:   String
    let isAllDay:         Bool
    /// The configured account label the event came from, in multi-account mode.
    let account:          String?
    /// Whether the signed-in user organises the event. Absent from older daemons: false.
    let isOrganizer:      Bool

    enum CodingKeys: String, CodingKey {
        case id
        case isOrganizer      = "is_organizer"
        case start
        case end
        case title
        case status
        case isNow            = "is_now"
        case webLink          = "web_link"
        case location
        case onlineMeetingUrl = "online_meeting_url"
        case organizer
        case isCancelled      = "is_cancelled"
        case responseStatus   = "response_status"
        case isAllDay         = "is_all_day"
        case account
    }

    init(from decoder: Decoder) throws {
        let c            = try decoder.container(keyedBy: CodingKeys.self)
        start            = try c.decodeIfPresent(Date.self,   forKey: .start)
        end              = try c.decodeIfPresent(Date.self,   forKey: .end)
        title            = try c.decode(String.self,          forKey: .title)
        status           = try c.decodeIfPresent(String.self, forKey: .status)           ?? ""
        isNow            = try c.decodeIfPresent(Bool.self,   forKey: .isNow)            ?? false
        webLink          = try c.decodeIfPresent(String.self, forKey: .webLink)
        location         = try c.decodeIfPresent(String.self, forKey: .location)
        onlineMeetingUrl = try c.decodeIfPresent(String.self, forKey: .onlineMeetingUrl)
        organizer        = try c.decodeIfPresent(String.self, forKey: .organizer)
        isCancelled      = try c.decodeIfPresent(Bool.self,   forKey: .isCancelled)      ?? false
        responseStatus   = try c.decodeIfPresent(String.self, forKey: .responseStatus)   ?? ""
        isAllDay         = try c.decodeIfPresent(Bool.self,   forKey: .isAllDay)         ?? false
        account          = try c.decodeIfPresent(String.self, forKey: .account)
        isOrganizer      = try c.decodeIfPresent(Bool.self,   forKey: .isOrganizer)      ?? false
        let wireId       = try c.decodeIfPresent(String.self, forKey: .id) ?? ""
        id = wireId.isEmpty ? "\(title)|\(start?.timeIntervalSince1970 ?? 0)" : wireId
    }
}

/// Mirrors `NextEvent` in `src/data/fred_calendar.rs`.
struct NextEvent: Decodable {
    let title:     String
    let inMinutes: Int

    enum CodingKeys: String, CodingKey {
        case title
        case inMinutes = "in_minutes"
    }
}

/// Mirrors `CalendarSnapshot` in `src/data/fred_calendar.rs`.
struct CalendarSnapshot: Decodable {
    let events:  [CalendarEvent]
    /// Invites waiting for the user's answer. Absent from older daemons: empty.
    let pendingInvites: [CalendarEvent]
    let next:    NextEvent?
    let sweater: String
    let stale:   Bool
    let error:   String?
    /// What the pane should show. Never `.fresh`/`.empty` after a failed fetch.
    /// Derived from the other fields when an older daemon omits it.
    let state:      SourceState
    /// Last successful fetch.
    let updatedAt:  Date?
    /// The sign-in prompt while a sign-in is pending.
    let authPrompt: DeviceFlowPrompt?
    /// When `state` is `.rateLimited`: when the daemon will ask the provider again.
    let retryAt:    Date?

    enum CodingKeys: String, CodingKey {
        case events
        case pendingInvites = "pending_invites"
        case next
        case sweater
        case stale
        case error
        case state
        case updatedAt  = "updated_at"
        case authPrompt = "auth_prompt"
        case retryAt    = "retry_at"
    }

    init(from decoder: Decoder) throws {
        let c   = try decoder.container(keyedBy: CodingKeys.self)
        events  = try c.decodeIfPresent([CalendarEvent].self, forKey: .events) ?? []
        pendingInvites = try c.decodeIfPresent([CalendarEvent].self, forKey: .pendingInvites) ?? []
        next    = try c.decodeIfPresent(NextEvent.self,       forKey: .next)
        sweater = try c.decodeIfPresent(String.self,          forKey: .sweater) ?? ""
        stale   = try c.decodeIfPresent(Bool.self,            forKey: .stale)   ?? false
        error   = try c.decodeIfPresent(String.self,          forKey: .error)
        updatedAt  = try c.decodeIfPresent(Date.self,             forKey: .updatedAt)
        authPrompt = try c.decodeIfPresent(DeviceFlowPrompt.self, forKey: .authPrompt)
        retryAt    = try c.decodeIfPresent(Date.self,             forKey: .retryAt)
        if let wire = try c.decodeIfPresent(SourceState.self, forKey: .state) {
            state = wire
        } else if authPrompt != nil {
            state = .unauthenticated
        } else if stale {
            state = .stale
        } else if error != nil {
            state = .error
        } else {
            state = events.isEmpty ? .empty : .fresh
        }
    }
}

// MARK: - Agent-authored pane layout (Phase 1: agent-driven-pane-layout)
//
// These types mirror the Rust `PaneTree` / `PaneContentWire` / `FocusLayoutModel`
// defined in `src/ipc/protocol.rs` and `src/ipc/pane_registry.rs`.
// Wire encoding uses `#[serde(tag = "kind", rename_all = "snake_case")]`, so:
//   leaf:  { "kind": "leaf",  "pane_id": "repl" }
//   split: { "kind": "split", "direction": "horizontal", "children": [...], "ratios": [0.5, 0.5] }
//
// `PaneTree` (`NostromoKit.PaneTree`, a typealias of `Hudson.Tree`),
// `SplitDirection` (`Hudson.Direction`), `LayoutChange` and
// `LayoutChangeClassifier` come from NostromoKit; the macOS module no longer
// declares its own. This file still locally re-declares (and thereby shadows,
// within the macOS module) `PaneContentWire` (+ its `Decodable`/`Equatable`)
// and `FocusLayoutModel`. `PaneFreshness` is not among them — it was
// de-duplicated in favor of `NostromoKit.PaneFreshness`. The remaining
// shadows are NOT mechanical deletes: `NostromoKit`'s
// `PaneContentWire: Decodable` throws on a malformed field where this file's
// silently defaults (`?? [:]`, `?? []`) — unifying them is filed as a todo,
// not done here. `.jsonSnapshot`/`.unknown`'s payload is `JSONValue` (below),
// a real `Equatable` enum with a keyed-container decode branch — NostromoKit's
// `PaneContentWire` still carries a bare `Any` for these two cases and
// compares via `NSObject`/`isEqual` bridging; that divergence is also filed as
// a todo rather than ported here.

// MARK: - Structured diff model (W2 — curated-agent-views)

/// One line within a [DiffHunkModel]. Mirrors `DiffLine` in
/// `src/ipc/protocol.rs`.
///
/// `oldN`/`newN` are the line's number on each side, `nil` where the line
/// doesn't exist on that side. They are what makes a diff line-addressable:
/// resolving `Anchor.line(path:line:)` to a row is a lookup on `newN`, falling
/// back to the removal row carrying that `oldN`.
struct DiffLineModel: Decodable, Equatable {
    enum Kind: String, Decodable, Equatable {
        case context, added, removed, meta
    }
    let kind:  Kind
    let oldN:  Int?
    let newN:  Int?
    /// Content with the diff marker stripped. A `.meta` line keeps its raw
    /// text, because there the marker *is* the content.
    let text:  String

    enum CodingKeys: String, CodingKey {
        case kind, text
        case oldN = "old_n"
        case newN = "new_n"
    }

    init(kind: Kind, oldN: Int?, newN: Int?, text: String) {
        self.kind = kind
        self.oldN = oldN
        self.newN = newN
        self.text = text
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = (try? c.decode(Kind.self, forKey: .kind)) ?? .context
        oldN = try c.decodeIfPresent(Int.self, forKey: .oldN)
        newN = try c.decodeIfPresent(Int.self, forKey: .newN)
        text = (try? c.decode(String.self, forKey: .text)) ?? ""
    }
}

/// One `@@ ... @@` hunk. Mirrors `DiffHunk` in `src/ipc/protocol.rs`.
struct DiffHunkModel: Decodable, Equatable {
    /// The verbatim `@@ -a,b +c,d @@ context` line, so the client renders what
    /// git actually said rather than reconstructing it.
    let header:   String
    let oldStart: Int
    let newStart: Int
    let lines:    [DiffLineModel]

    enum CodingKeys: String, CodingKey {
        case header, lines
        case oldStart = "old_start"
        case newStart = "new_start"
    }

    init(header: String, oldStart: Int, newStart: Int, lines: [DiffLineModel]) {
        self.header   = header
        self.oldStart = oldStart
        self.newStart = newStart
        self.lines    = lines
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        header   = (try? c.decode(String.self, forKey: .header)) ?? ""
        oldStart = (try? c.decode(Int.self, forKey: .oldStart)) ?? 1
        newStart = (try? c.decode(Int.self, forKey: .newStart)) ?? 1
        lines    = (try? c.decode([DiffLineModel].self, forKey: .lines)) ?? []
    }
}

/// One file's change within a diff. Mirrors `DiffFile` in
/// `src/ipc/protocol.rs`.
struct DiffFileModel: Decodable, Equatable {
    enum Status: String, Decodable, Equatable {
        case added, removed, modified, renamed
    }
    /// The path on the new side (or, for a removal, the only path it has).
    let path:      String
    /// Where a renamed file came from.
    let oldPath:   String?
    let status:    Status
    let additions: Int
    let deletions: Int
    let hunks:     [DiffHunkModel]

    enum CodingKeys: String, CodingKey {
        case path, status, additions, deletions, hunks
        case oldPath = "old_path"
    }

    init(
        path:      String,
        oldPath:   String? = nil,
        status:    Status,
        additions: Int,
        deletions: Int,
        hunks:     [DiffHunkModel]
    ) {
        self.path      = path
        self.oldPath   = oldPath
        self.status    = status
        self.additions = additions
        self.deletions = deletions
        self.hunks     = hunks
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path      = (try? c.decode(String.self, forKey: .path)) ?? ""
        oldPath   = try c.decodeIfPresent(String.self, forKey: .oldPath)
        status    = (try? c.decode(Status.self, forKey: .status)) ?? .modified
        additions = (try? c.decode(Int.self, forKey: .additions)) ?? 0
        deletions = (try? c.decode(Int.self, forKey: .deletions)) ?? 0
        hunks     = (try? c.decode([DiffHunkModel].self, forKey: .hunks)) ?? []
    }
}

/// The payload of `PaneContentWire.code`: a file's contents at a revision.
///
/// Carries text plus the line number its first line represents, rather than an
/// array of per-line objects — the client splits and numbers, which keeps a
/// whole-file payload the same size as the `.text` variant it replaces.
struct CodePayload: Decodable, Equatable {
    let path:      String
    /// A git SHA/ref, or `"working"` for the on-disk working tree.
    let revision:  String
    /// The line number `text`'s first line represents.
    let firstLine: Int
    let text:      String

    enum CodingKeys: String, CodingKey {
        case path, revision, text
        case firstLine = "first_line"
    }

    init(path: String, revision: String, firstLine: Int, text: String) {
        self.path      = path
        self.revision  = revision
        self.firstLine = firstLine
        self.text      = text
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path      = (try? c.decode(String.self, forKey: .path)) ?? ""
        revision  = (try? c.decode(String.self, forKey: .revision)) ?? ""
        firstLine = (try? c.decode(Int.self, forKey: .firstLine)) ?? 1
        text      = (try? c.decode(String.self, forKey: .text)) ?? ""
    }
}

/// The payload of `PaneContentWire.diff`: a PR's change, structured per file.
struct DiffPayload: Decodable, Equatable {
    let repo:   String
    let number: Int?
    /// Per-file structure. Empty when `tooLarge` is set.
    let files:  [DiffFileModel]
    /// True when the daemon's fetch hit its own large-diff gate. The view must
    /// then say so explicitly and name `changedFiles`, rather than render an
    /// empty `files` list as "this PR changes nothing".
    let tooLarge: Bool
    /// How many files the PR changes — the only thing a `tooLarge` diff can
    /// still say about its own size.
    let changedFiles: Int

    enum CodingKeys: String, CodingKey {
        case repo, number, files
        case tooLarge     = "too_large"
        case changedFiles = "changed_files"
    }

    init(
        repo:         String,
        number:       Int?,
        files:        [DiffFileModel],
        tooLarge:     Bool = false,
        changedFiles: Int  = 0
    ) {
        self.repo         = repo
        self.number       = number
        self.files        = files
        self.tooLarge     = tooLarge
        self.changedFiles = changedFiles
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        repo         = (try? c.decode(String.self, forKey: .repo)) ?? ""
        number       = try c.decodeIfPresent(Int.self, forKey: .number)
        files        = (try? c.decode([DiffFileModel].self, forKey: .files)) ?? []
        tooLarge     = (try? c.decode(Bool.self, forKey: .tooLarge)) ?? false
        changedFiles = (try? c.decode(Int.self, forKey: .changedFiles)) ?? 0
    }
}

// MARK: - Markdown block model (W3 — curated-agent-views, bet B5)

/// Inline markdown content within an `MdBlock`. Mirrors `MdSpan` in
/// `src/ipc/protocol.rs` (macOS-local copy — see `NostromoKit.MdSpan` for the
/// shared one iOS uses).
indirect enum MdSpan: Equatable {
    case text(String)
    case code(String)
    case emph([MdSpan])
    case strong([MdSpan])
    case strike([MdSpan])
    case link(spans: [MdSpan], url: String)
    case image(alt: String, url: String)
}

extension MdSpan: Decodable {
    private enum CodingKeys: String, CodingKey { case kind, text, spans, url, alt }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .kind) {
        case "text":
            self = .text((try? c.decode(String.self, forKey: .text)) ?? "")
        case "code":
            self = .code((try? c.decode(String.self, forKey: .text)) ?? "")
        case "emph":
            self = .emph((try? c.decode([MdSpan].self, forKey: .spans)) ?? [])
        case "strong":
            self = .strong((try? c.decode([MdSpan].self, forKey: .spans)) ?? [])
        case "strike":
            self = .strike((try? c.decode([MdSpan].self, forKey: .spans)) ?? [])
        case "link":
            self = .link(
                spans: (try? c.decode([MdSpan].self, forKey: .spans)) ?? [],
                url: (try? c.decode(String.self, forKey: .url)) ?? ""
            )
        case "image":
            self = .image(
                alt: (try? c.decode(String.self, forKey: .alt)) ?? "",
                url: (try? c.decode(String.self, forKey: .url)) ?? ""
            )
        default:
            self = .text("")
        }
    }
}

/// A block-level markdown element, produced server-side from raw markdown.
/// Mirrors `MdBlock` in `src/ipc/protocol.rs` (macOS-local copy).
indirect enum MdBlock: Equatable {
    case paragraph([MdSpan])
    case heading(level: Int, spans: [MdSpan])
    case codeBlock(lang: String?, text: String)
    case list(ordered: Bool, start: Int?, items: [[MdBlock]])
    case quote([MdBlock])
    case table(header: [[MdSpan]], rows: [[[MdSpan]]])
    case rule
}

extension MdBlock: Decodable {
    private enum CodingKeys: String, CodingKey {
        case kind, spans, level, lang, text, ordered, start, items, blocks, header, rows
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .kind) {
        case "paragraph":
            self = .paragraph((try? c.decode([MdSpan].self, forKey: .spans)) ?? [])
        case "heading":
            self = .heading(
                level: (try? c.decode(Int.self, forKey: .level)) ?? 1,
                spans: (try? c.decode([MdSpan].self, forKey: .spans)) ?? []
            )
        case "code_block":
            self = .codeBlock(
                lang: try? c.decodeIfPresent(String.self, forKey: .lang),
                text: (try? c.decode(String.self, forKey: .text)) ?? ""
            )
        case "list":
            self = .list(
                ordered: (try? c.decode(Bool.self, forKey: .ordered)) ?? false,
                start: try? c.decodeIfPresent(Int.self, forKey: .start),
                items: (try? c.decode([[MdBlock]].self, forKey: .items)) ?? []
            )
        case "quote":
            self = .quote((try? c.decode([MdBlock].self, forKey: .blocks)) ?? [])
        case "table":
            self = .table(
                header: (try? c.decode([[MdSpan]].self, forKey: .header)) ?? [],
                rows: (try? c.decode([[[MdSpan]]].self, forKey: .rows)) ?? []
            )
        case "rule":
            self = .rule
        default:
            self = .paragraph([])
        }
    }
}

// MARK: - PR conversation threads (W3 — curated-agent-views)

/// Mirrors `ConversationThreadKind` in `src/ipc/protocol.rs` (macOS-local copy).
enum ConversationThreadKind: String, Decodable, Equatable {
    case issue, review, inline
}

/// Mirrors `ConversationComment` in `src/ipc/protocol.rs` (macOS-local copy).
struct ConversationCommentModel: Decodable, Equatable, Identifiable {
    let id: String
    let author: String
    let createdAt: Date
    let body: [MdBlock]

    private enum CodingKeys: String, CodingKey {
        case id, author, body
        case createdAt = "created_at"
    }

    init(id: String, author: String, createdAt: Date, body: [MdBlock]) {
        self.id = id
        self.author = author
        self.createdAt = createdAt
        self.body = body
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id        = (try? c.decode(String.self, forKey: .id)) ?? ""
        author    = (try? c.decode(String.self, forKey: .author)) ?? ""
        createdAt = (try? c.decode(Date.self, forKey: .createdAt)) ?? Date(timeIntervalSince1970: 0)
        body      = (try? c.decode([MdBlock].self, forKey: .body)) ?? []
    }
}

/// Mirrors `ConversationThread` in `src/ipc/protocol.rs` (macOS-local copy).
struct ConversationThreadModel: Decodable, Equatable, Identifiable {
    let id: String
    let kind: ConversationThreadKind
    let path: String?
    let line: Int?
    let diffHunk: String?
    let resolved: Bool
    let comments: [ConversationCommentModel]

    private enum CodingKeys: String, CodingKey {
        case id, kind, path, line, resolved, comments
        case diffHunk = "diff_hunk"
    }

    init(
        id: String,
        kind: ConversationThreadKind,
        path: String?,
        line: Int?,
        diffHunk: String?,
        resolved: Bool,
        comments: [ConversationCommentModel]
    ) {
        self.id = id
        self.kind = kind
        self.path = path
        self.line = line
        self.diffHunk = diffHunk
        self.resolved = resolved
        self.comments = comments
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id       = (try? c.decode(String.self, forKey: .id)) ?? ""
        kind     = (try? c.decode(ConversationThreadKind.self, forKey: .kind)) ?? .issue
        path     = try? c.decodeIfPresent(String.self, forKey: .path)
        line     = try? c.decodeIfPresent(Int.self, forKey: .line)
        diffHunk = try? c.decodeIfPresent(String.self, forKey: .diffHunk)
        resolved = (try? c.decode(Bool.self, forKey: .resolved)) ?? false
        comments = (try? c.decode([ConversationCommentModel].self, forKey: .comments)) ?? []
    }
}

/// Mirrors the `PrConversation` variant of `PaneContentWire` in
/// `src/ipc/protocol.rs` (macOS-local copy).
struct PrConversationPayload: Decodable, Equatable {
    let repo: String
    let number: Int?
    let title: String
    let author: String
    let url: String
    let body: [MdBlock]
    let threads: [ConversationThreadModel]
    let conversationError: String?

    private enum CodingKeys: String, CodingKey {
        case repo, number, title, author, url, body, threads
        case conversationError = "conversation_error"
    }

    init(
        repo: String,
        number: Int?,
        title: String,
        author: String,
        url: String,
        body: [MdBlock],
        threads: [ConversationThreadModel],
        conversationError: String?
    ) {
        self.repo = repo
        self.number = number
        self.title = title
        self.author = author
        self.url = url
        self.body = body
        self.threads = threads
        self.conversationError = conversationError
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        repo              = (try? c.decode(String.self, forKey: .repo)) ?? ""
        number            = try? c.decodeIfPresent(Int.self, forKey: .number)
        title             = (try? c.decode(String.self, forKey: .title)) ?? ""
        author            = (try? c.decode(String.self, forKey: .author)) ?? ""
        url               = (try? c.decode(String.self, forKey: .url)) ?? ""
        body              = (try? c.decode([MdBlock].self, forKey: .body)) ?? []
        threads           = (try? c.decode([ConversationThreadModel].self, forKey: .threads)) ?? []
        conversationError = try? c.decodeIfPresent(String.self, forKey: .conversationError)
    }
}

/// One section of a `ticket` view's description. Mirrors `TicketSection` in
/// `src/ipc/protocol.rs` (macOS-local copy).
struct TicketSectionModel: Decodable, Equatable {
    let name: String
    let heading: [MdSpan]?
    let blocks: [MdBlock]

    private enum CodingKeys: String, CodingKey { case name, heading, blocks }

    init(name: String, heading: [MdSpan]?, blocks: [MdBlock]) {
        self.name = name
        self.heading = heading
        self.blocks = blocks
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name    = (try? c.decode(String.self, forKey: .name)) ?? ""
        heading = try? c.decodeIfPresent([MdSpan].self, forKey: .heading)
        blocks  = (try? c.decode([MdBlock].self, forKey: .blocks)) ?? []
    }
}

/// One comment on a ticket, 1-indexed. Mirrors `TicketComment` in
/// `src/ipc/protocol.rs` (macOS-local copy).
struct TicketCommentModel: Decodable, Equatable, Identifiable {
    var id: Int { index }
    let index: Int
    let author: String
    let createdAt: Date
    let blocks: [MdBlock]

    private enum CodingKeys: String, CodingKey {
        case index, author, blocks
        case createdAt = "created_at"
    }

    init(index: Int, author: String, createdAt: Date, blocks: [MdBlock]) {
        self.index = index
        self.author = author
        self.createdAt = createdAt
        self.blocks = blocks
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        index     = (try? c.decode(Int.self, forKey: .index)) ?? 0
        author    = (try? c.decode(String.self, forKey: .author)) ?? ""
        createdAt = (try? c.decode(Date.self, forKey: .createdAt)) ?? Date(timeIntervalSince1970: 0)
        blocks    = (try? c.decode([MdBlock].self, forKey: .blocks)) ?? []
    }
}

/// The payload of `PaneContentWire.ticket`: an issue-tracker ticket (W4).
/// Mirrors the `Ticket` variant of `PaneContentWire` in `src/ipc/protocol.rs`
/// (macOS-local copy).
struct TicketPayload: Decodable, Equatable {
    let provider: String
    let key: String
    let summary: String
    let status: String
    let assignee: String?
    let url: String
    let sections: [TicketSectionModel]
    let comments: [TicketCommentModel]

    private enum CodingKeys: String, CodingKey {
        case provider, key, summary, status, assignee, url, sections, comments
    }

    init(
        provider: String,
        key: String,
        summary: String,
        status: String,
        assignee: String?,
        url: String,
        sections: [TicketSectionModel],
        comments: [TicketCommentModel]
    ) {
        self.provider = provider
        self.key = key
        self.summary = summary
        self.status = status
        self.assignee = assignee
        self.url = url
        self.sections = sections
        self.comments = comments
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        provider = (try? c.decode(String.self, forKey: .provider)) ?? ""
        key      = (try? c.decode(String.self, forKey: .key)) ?? ""
        summary  = (try? c.decode(String.self, forKey: .summary)) ?? ""
        status   = (try? c.decode(String.self, forKey: .status)) ?? ""
        assignee = try? c.decodeIfPresent(String.self, forKey: .assignee)
        url      = (try? c.decode(String.self, forKey: .url)) ?? ""
        sections = (try? c.decode([TicketSectionModel].self, forKey: .sections)) ?? []
        comments = (try? c.decode([TicketCommentModel].self, forKey: .comments)) ?? []
    }
}

/// Content payload pushed to a single pane, decoupled from layout geometry.
enum PaneContentWire {
    case text(String)
    case jsonSnapshot(JSONValue)
    /// A `json_snapshot` whose frame carries the daemon's A2UI `interface`. `value` is kept for the
    /// native list drawn when the interface cannot be (render failure).
    case describedInterface(DescribedInterfacePayload, value: JSONValue)
    /// Typed list of PR queue items; rendered by `PerriPRRow`.
    case prList([PrListItemModel])
    /// A `pr_list` whose frame carries the curated queue's `curation`: the Perri pane's content.
    case curatedPrList(PerriQueueContent)
    /// Transient loading state — agent signals it is refreshing this pane.
    case loading
    /// Agent encountered an error fetching this pane's data.
    case error(String)
    /// A file's contents at a revision, line-addressable (W2).
    case code(CodePayload)
    /// A PR's change, structured per file/hunk/line (W2).
    case diff(DiffPayload)
    /// A PR's description and comment/review threads, markdown-parsed (W3).
    case prConversation(PrConversationPayload)
    /// An issue-tracker ticket (W4).
    case ticket(TicketPayload)
    /// A terminal pane. The Mac draws it from `TerminalSessionStore` (routed by pane id), so this
    /// content is never rendered; it exists so the daemon's placeholder decodes as what it is.
    case terminal(TerminalPlaceholder)
    /// A daemon-rendered document (Huey's report, context and setup panes): a dated title, an
    /// optional banner, markdown blocks and the actions the reader may take.
    case document(DocumentPayload)
    /// A future content kind not yet recognised by this client version.
    case unknown(JSONValue)
}

/// How loudly a `DocBanner` speaks. An unknown level decodes as `.info`.
enum DocBannerLevel: String, Equatable {
    case info, warning
}

/// A line above a document's body (for example why today's report is missing).
struct DocBanner: Decodable, Equatable {
    let level: DocBannerLevel
    let text: String

    private enum CodingKeys: String, CodingKey { case level, text }

    init(level: DocBannerLevel, text: String) {
        self.level = level
        self.text = text
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let raw = (try? c.decode(String.self, forKey: .level)) ?? "info"
        level = DocBannerLevel(rawValue: raw) ?? .info
        text = (try? c.decode(String.self, forKey: .text)) ?? ""
    }
}

/// One button of a document. `id` is sent back in `pane_action`.
struct DocAction: Decodable, Equatable {
    let id: String
    let label: String
    let primary: Bool

    private enum CodingKeys: String, CodingKey { case id, label, primary }

    init(id: String, label: String, primary: Bool = false) {
        self.id = id
        self.label = label
        self.primary = primary
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = (try? c.decode(String.self, forKey: .id)) ?? ""
        label = (try? c.decode(String.self, forKey: .label)) ?? ""
        primary = (try? c.decodeIfPresent(Bool.self, forKey: .primary)) ?? false
    }
}

/// The payload of `PaneContentWire.document`. Mirrors the `Document` variant of
/// `PaneContentWire` in `src/ipc/protocol.rs` (macOS-local copy).
struct DocumentPayload: Decodable, Equatable {
    let title: String
    let banner: DocBanner?
    let blocks: [MdBlock]
    let actions: [DocAction]

    private enum CodingKeys: String, CodingKey { case title, banner, blocks, actions }

    init(title: String, banner: DocBanner? = nil, blocks: [MdBlock] = [], actions: [DocAction] = []) {
        self.title = title
        self.banner = banner
        self.blocks = blocks
        self.actions = actions
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        title = (try? c.decode(String.self, forKey: .title)) ?? ""
        banner = (try? c.decodeIfPresent(DocBanner.self, forKey: .banner)) ?? nil
        // Element-wise: one malformed block or action is skipped, never the whole array.
        blocks = ((try? c.decode([LossyElement<MdBlock>].self, forKey: .blocks)) ?? []).compactMap(\.value)
        actions = ((try? c.decode([LossyElement<DocAction>].self, forKey: .actions)) ?? [])
            .compactMap(\.value).filter { !$0.id.isEmpty && !$0.label.isEmpty }
    }
}

/// One array element that decodes to nil instead of failing the whole array.
private struct LossyElement<T: Decodable>: Decodable {
    let value: T?
    init(from decoder: Decoder) throws { value = try? T(from: decoder) }
}

/// The `terminal` pane content (`PaneContentWire::Terminal` in `src/ipc/protocol.rs`): a placeholder
/// for clients that cannot attach (iOS). macOS-local copy of `NostromoKit.TerminalPlaceholder`.
struct TerminalPlaceholder: Decodable, Equatable {
    let terminalId: String
    let label: String
    /// Nil for a local terminal.
    let environment: String?

    private enum CodingKeys: String, CodingKey { case terminalId = "terminal_id", label, environment }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        terminalId = (try? c.decode(String.self, forKey: .terminalId)) ?? ""
        label = (try? c.decode(String.self, forKey: .label)) ?? "Terminal"
        environment = (try? c.decodeIfPresent(String.self, forKey: .environment)) ?? nil
    }
}

extension PaneContentWire: Decodable {
    private enum CodingKeys: String, CodingKey {
        case kind, text, value, items, message, interface, curation
    }

    init(from decoder: Decoder) throws {
        let c    = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try c.decode(String.self, forKey: .kind)
        switch kind {
        case "text":
            let t = try c.decode(String.self, forKey: .text)
            self = .text(t)
        case "json_snapshot":
            let raw = (try? c.decode(JSONValue.self, forKey: .value)) ?? .object([:])
            if c.contains(.interface) {
                if let payload = try? c.decode(DescribedInterfacePayload.self, forKey: .interface) {
                    self = .describedInterface(payload, value: raw)
                    break
                }
                wireLog.debug("json_snapshot interface did not decode; drawing the native list")
            }
            self = .jsonSnapshot(raw)
        case "pr_list":
            let items = (try? c.decode([PrListItemModel].self, forKey: .items)) ?? []
            if let info = try? c.decode(PerriCurationInfo.self, forKey: .curation) {
                self = .curatedPrList(PerriQueueContent(items: items, info: info))
            } else {
                self = .prList(items)
            }
        case "loading":
            self = .loading
        case "error":
            let msg = (try? c.decodeIfPresent(String.self, forKey: .message)) ?? "An error occurred"
            self = .error(msg)
        case "code":
            // Decoded from the decoder rather than the keyed container: the
            // payload's fields are siblings of `kind`, not nested under it.
            self = .code(try CodePayload(from: decoder))
        case "diff":
            self = .diff(try DiffPayload(from: decoder))
        case "pr_conversation":
            self = .prConversation(try PrConversationPayload(from: decoder))
        case "ticket":
            self = .ticket(try TicketPayload(from: decoder))
        case "terminal":
            self = .terminal(try TerminalPlaceholder(from: decoder))
        case "document":
            self = .document(try DocumentPayload(from: decoder))
        default:
            let raw = (try? JSONValue(from: decoder)) ?? .object([:])
            self = .unknown(raw)
        }
    }
}

extension PaneContentWire: Equatable {
    /// Every case now compares structurally, including `.jsonSnapshot` and
    /// `.unknown`. Those two used to hard-code `false` unconditionally — a
    /// deliberate conservative choice ("report changed rather than risk a
    /// false unchanged") that was defensible only while their payload was an
    /// uncomparable `Any`. Now that it's a real `Equatable` `JSONValue`, that
    /// conservatism just costs a spurious re-render of every pane in every
    /// window on every daemon push (the no-op-write guard at
    /// `AppStore.swift:876-880` could never fire for these two kinds), so the
    /// conservative default is gone.
    static func == (lhs: PaneContentWire, rhs: PaneContentWire) -> Bool {
        switch (lhs, rhs) {
        case (.text(let a), .text(let b)):
            return a == b
        case (.loading, .loading):
            return true
        case (.error(let a), .error(let b)):
            return a == b
        case (.prList(let a), .prList(let b)):
            return a == b
        case (.curatedPrList(let a), .curatedPrList(let b)):
            return a == b
        case (.code(let a), .code(let b)):
            return a == b
        case (.diff(let a), .diff(let b)):
            return a == b
        case (.prConversation(let a), .prConversation(let b)):
            return a == b
        case (.ticket(let a), .ticket(let b)):
            return a == b
        case (.terminal(let a), .terminal(let b)):
            return a == b
        case (.document(let a), .document(let b)):
            return a == b
        case (.jsonSnapshot(let a), .jsonSnapshot(let b)):
            return a == b
        case (.describedInterface(let a, _), .describedInterface(let b, _)):
            // Version plus messages; the value is derived from the same data the messages carry.
            return a == b
        case (.unknown(let a), .unknown(let b)):
            return a == b
        default:
            return false
        }
    }
}

/// A single point of interest inside a pane's content — "the one place to
/// land." Mirrors `Anchor` in `src/ipc/protocol.rs` (macOS-local copy — see
/// `NostromoKit.Anchor` for the shared one iOS uses). W1 transports every
/// variant but renders none of them; only `PaneAddress.reason` is rendered
/// (as a tab caption) in this wedge.
enum Anchor: Equatable {
    case line(path: String?, line: Int)
    case comment(id: String)
    case section(name: String)
    case queueRow(repo: String, number: Int)
}

extension Anchor: Decodable {
    private enum CodingKeys: String, CodingKey { case kind, path, line, id, name, repo, number }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .kind) {
        case "line":
            self = .line(
                path: try c.decodeIfPresent(String.self, forKey: .path),
                line: try c.decode(Int.self, forKey: .line)
            )
        case "comment":
            self = .comment(id: try c.decode(String.self, forKey: .id))
        case "section":
            self = .section(name: try c.decode(String.self, forKey: .name))
        case "queue_row":
            self = .queueRow(
                repo:   try c.decode(String.self, forKey: .repo),
                number: try c.decode(Int.self,    forKey: .number)
            )
        case let other:
            throw DecodingError.dataCorruptedError(
                forKey: .kind, in: c,
                debugDescription: "unknown Anchor kind: \(other)"
            )
        }
    }
}

/// A range to highlight within a pane's content. See `Anchor` for the
/// single-point counterpart. Mirrors `Emphasis` in `src/ipc/protocol.rs`.
enum Emphasis: Equatable {
    case lineRange(path: String?, start: Int, end: Int)
    case comment(id: String)
    case section(name: String)
    case textRange(start: Int, end: Int)
    case queueRow(repo: String, number: Int)
}

extension Emphasis: Decodable {
    private enum CodingKeys: String, CodingKey { case kind, path, start, end, id, name, repo, number }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .kind) {
        case "line_range":
            self = .lineRange(
                path:  try c.decodeIfPresent(String.self, forKey: .path),
                start: try c.decode(Int.self, forKey: .start),
                end:   try c.decode(Int.self, forKey: .end)
            )
        case "comment":
            self = .comment(id: try c.decode(String.self, forKey: .id))
        case "section":
            self = .section(name: try c.decode(String.self, forKey: .name))
        case "text_range":
            self = .textRange(
                start: try c.decode(Int.self, forKey: .start),
                end:   try c.decode(Int.self, forKey: .end)
            )
        case "queue_row":
            self = .queueRow(
                repo:   try c.decode(String.self, forKey: .repo),
                number: try c.decode(Int.self,    forKey: .number)
            )
        case let other:
            throw DecodingError.dataCorruptedError(
                forKey: .kind, in: c,
                debugDescription: "unknown Emphasis kind: \(other)"
            )
        }
    }
}

/// Where to look inside a pane's content, and why. Mirrors `PaneAddress` in
/// `src/ipc/protocol.rs`. A sibling of `PaneFreshness` on `pane_content`, not
/// folded into `PaneContentWire`, so it can be re-sent cheaply without
/// re-sending content.
struct PaneAddress: Decodable, Equatable {
    let anchor:   Anchor?
    let emphasis: [Emphasis]
    /// One short human-readable phrase explaining why this was shown.
    let reason:   String?

    private enum CodingKeys: String, CodingKey { case anchor, emphasis, reason }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        // `try?`, not `decodeIfPresent`: see the matching NostromoKit
        // PaneAddress decoder for why (a future/unrecognized Anchor kind must
        // drop only the anchor, not the whole PaneContent message).
        anchor   = try? c.decodeIfPresent(Anchor.self, forKey: .anchor) ?? nil
        emphasis = PaneAddress.decodeEmphasis(from: c)
        reason   = try c.decodeIfPresent(String.self, forKey: .reason)
    }

    /// Decode `emphasis` **element by element**, keeping everything that
    /// decodes and dropping only what does not.
    ///
    /// The obvious `(try? c.decode([Emphasis].self, …)) ?? []` is all-or-
    /// nothing: `Emphasis.init(from:)` throws on an unrecognized `kind`,
    /// `Array`'s synthesized decode propagates that for the whole array, and
    /// the outer `try?` swallows it. One emphasis kind newer than this client
    /// build therefore discarded every sibling element the client *did*
    /// understand — the operator saw a pane that scrolled to the right line
    /// with no band on it, indistinguishable from the daemon having sent no
    /// emphasis at all. (Found while chasing W3; not W3's root cause, which
    /// was the gutter painting over the band. A real blind spot either way,
    /// and the same class as the `pane_content` decode fix in `2dcc6f0`.)
    ///
    /// `LenientEmphasis` never throws, which is what makes the per-element
    /// loop safe: an `UnkeyedDecodingContainer` does not advance past an
    /// element whose `decode` threw, so a naive `while !isAtEnd { try? … }`
    /// would spin forever on the first bad element.
    private static func decodeEmphasis(from c: KeyedDecodingContainer<CodingKeys>) -> [Emphasis] {
        guard let lenient = try? c.decode([LenientEmphasis].self, forKey: .emphasis) else {
            // Absent, or present but not an array at all — nothing to salvage.
            return []
        }
        let kept = lenient.compactMap(\.value)
        if kept.count < lenient.count {
            // Counts only, never content. Rare by construction: this fires
            // only when the daemon ships an emphasis kind this build predates.
            wireLog.error("""
                pane address dropped \(lenient.count - kept.count, privacy: .public) of \
                \(lenient.count, privacy: .public) emphasis element(s) it could not decode
                """)
        }
        return kept
    }

    /// A single `Emphasis` that decodes to `nil` instead of throwing. See
    /// `decodeEmphasis(from:)`.
    private struct LenientEmphasis: Decodable {
        let value: Emphasis?
        init(from decoder: Decoder) throws { value = try? Emphasis(from: decoder) }
    }

    /// Whether this address points at the queue row for `repo`#`number`
    /// (W5 — curated-agent-views).
    ///
    /// Anchor and emphasis both count: an agent that anchored the queue on a
    /// row and one that emphasised it both meant "this one", and a row that
    /// scrolled into view unmarked would be the anchor doing half its job.
    ///
    /// Purely a rendering question — nothing here is selection. It does not
    /// change the daemon's selected index, the current-PR state, or what the
    /// queue's load/approve affordances act on.
    ///
    /// Mirrors `NostromoKit.PaneAddress.marks(repo:number:)`; the two exist
    /// because this app decodes its own copy of the pane wire types.
    func marks(repo: String, number: Int) -> Bool {
        if case .queueRow(let r, let n) = anchor, r == repo, n == number { return true }
        return emphasis.contains { e in
            if case .queueRow(let r, let n) = e { return r == repo && n == number }
            return false
        }
    }
}

/// Live layout state for a single focus (stored in AppStore, keyed by tag).
struct FocusLayoutModel {
    /// The pane tree for this focus.
    var tree: PaneTree
    /// The agent's hint for which pane to foreground (used by iOS degradation).
    var focusedPane: String?
    /// Per-pane text/json content, keyed by pane_id.
    var paneContent: [String: PaneContentWire] = [:]
    /// Per-pane freshness, keyed by pane_id. Absent entry == no freshness
    /// concept for that pane (e.g. agent-authored content via `set_pane_content`).
    var paneFreshness: [String: PaneFreshness] = [:]
    /// Per-pane address, keyed by pane_id (W1 — curated-agent-views). Absent
    /// entry == no addressing concept pushed for that pane yet.
    var paneAddress: [String: PaneAddress] = [:]

    static let initial = FocusLayoutModel(tree: .replLeaf, focusedPane: nil)
}

// MARK: - Decision modal (W6)

/// A daemon-driven decision request awaiting the operator's answer.
/// Mirrors `ServerMsg::DecisionRequest` in `src/ipc/protocol.rs`.
struct PendingDecision: Equatable {
    let tag: String
    let requestId: String
    let prompt: String
    let detail: String?
    let choices: [DecisionChoiceWire]
    let contextPaneId: String?
}

/// How a daemon-driven decision request was ultimately resolved — the
/// multi-window decision-sheet fix's backstop notice. Mirrors
/// `ServerMsg::DecisionResolved` / `DecisionResolution` in
/// `src/ipc/protocol.rs`. `resolution` is one of `"answered"`, `"dismissed"`,
/// `"timeout"`, or `"cancelled"`; `choiceId` is non-nil only when
/// `resolution == "answered"`.
struct ResolvedDecision: Equatable {
    let tag: String
    let requestId: String
    let resolution: String
    let choiceId: String?
}

/// A decoded JSON value that can be compared structurally. Replaces the
/// former `AnyDecodable`, which had no keyed-container branch and therefore
/// decoded every JSON *object* to `""` — silently dropping `json_snapshot`
/// content and making structural equality impossible (which is why
/// `PaneContentWire`'s `Equatable` conformance used to hard-code `false` for
/// `.jsonSnapshot`/`.unknown`). NostromoKit's own copy already decodes
/// objects (see `AnyDecodable.DynamicKey` in
/// `Shared/NostromoKit/Sources/NostromoKit/Wire/PaneLayout.swift`); this
/// closes that divergence on the macOS side.
///
/// `internal`, not `private` — `Models.swift` is compiled directly into the
/// `NostromoTests` logic-test target (see the header comment atop
/// `PaneContentWireEqualityTests.swift`), and those tests construct
/// `JSONValue` values directly. `Equatable` is auto-synthesized: every
/// associated value (`String`, `Int`, `Double`, `Bool`, `[JSONValue]`,
/// `[String: JSONValue]`) is itself `Equatable`.
indirect enum JSONValue: Decodable, Equatable {
    case string(String)
    case int(Int)
    case double(Double)
    case bool(Bool)
    case null
    case array([JSONValue])
    case object([String: JSONValue])

    private struct DynamicKey: CodingKey {
        let stringValue: String
        let intValue: Int?
        init?(stringValue: String) { self.stringValue = stringValue; self.intValue = nil }
        init?(intValue: Int) { self.stringValue = "\(intValue)"; self.intValue = intValue }
    }

    init(from decoder: Decoder) throws {
        // Keyed, then unkeyed, then single-value: for any given JSON node
        // exactly one of these three container requests actually succeeds
        // (an object supports only `container(keyedBy:)`, an array only
        // `unkeyedContainer()`), so the order between the first two doesn't
        // matter — what matters is that BOTH are tried before falling back to
        // scalars. The single-value container is checked last because
        // requesting it always succeeds regardless of underlying shape; only
        // the subsequent `decode(_:)` call on it can fail.
        if let c = try? decoder.container(keyedBy: DynamicKey.self) {
            var dict: [String: JSONValue] = [:]
            for key in c.allKeys {
                dict[key.stringValue] = try c.decode(JSONValue.self, forKey: key)
            }
            self = .object(dict)
            return
        }
        if var c = try? decoder.unkeyedContainer() {
            var arr: [JSONValue] = []
            while !c.isAtEnd {
                arr.append(try c.decode(JSONValue.self))
            }
            self = .array(arr)
            return
        }
        let c = try decoder.singleValueContainer()
        if c.decodeNil() { self = .null; return }
        if let b = try? c.decode(Bool.self)   { self = .bool(b);   return }
        if let i = try? c.decode(Int.self)    { self = .int(i);    return }
        if let d = try? c.decode(Double.self) { self = .double(d); return }
        if let s = try? c.decode(String.self) { self = .string(s); return }
        self = .null
    }
}
