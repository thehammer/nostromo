import Combine
import Foundation

// The environment-access state the Mac keeps, and every string the tunnel confirm sheet, the policy
// sheet and the banners show. Nothing here imports AppKit: it compiles into the test target too.
//
// What opens a production database tunnel is a person's click on Open (`EnvTunnelConfirmSheet`). This
// store only remembers what the daemon asked, decides whether a click may count (the sheet has been up
// a second, and its window is key), sends each answer exactly once, and words the outcomes. Anything it
// cannot show truthfully is answered Deny, never left for the daemon to time out.

// MARK: - What the sheets and banners say

struct EnvTunnelSheetRow: Equatable {
    let label: String
    let value: String

    /// "Environment: Production".
    var text: String { "\(label): \(value)" }
}

/// What the "Open a production database connection?" sheet says.
struct EnvTunnelSheetModel: Equatable {
    let title: String
    /// Environment, Access, Database, Launcher, Asked by, Closes after: in that order.
    let rows: [EnvTunnelSheetRow]
    let footer: String
    /// "Open for 15 minutes".
    let openTitle: String
    let denyTitle: String
    /// Production's title and rows wear the app's warning tint.
    let isProduction: Bool
}

enum EnvAccessBannerSeverity: Equatable {
    case info, warning
}

/// A one-line banner.
struct EnvAccessBanner: Equatable {
    let message: String
    let severity: EnvAccessBannerSeverity
}

/// What the process watcher (G2w) did about an AWS session started outside Nostromo.
struct EnvTunnelNotice: Equatable {
    enum Kind: Equatable { case killed, seen }
    let kind: Kind
    let focusTag: String?
}

/// One entry, or one changed setting, in the reload preview.
struct EnvPolicyPreviewItem: Equatable {
    /// What the entry is ("<id> · Production · Read-only · …", "<name> · can open: …").
    let line: String
    /// "Added", "Removed", "Changed: where it connects, read-only user"; nil when unchanged or unknown.
    let changeLine: String?
    /// Plain words for a change that loosens or moves a sensitive tunnel, shown in the warning style.
    let warnings: [String]
    /// Production entries wear the warning tint.
    let isProduction: Bool
}

/// The reload preview, in the order the sheet shows it: what is added or changed first, then what goes,
/// then what stays the same (collapsed).
struct EnvPolicyPreviewSections: Equatable {
    /// Above the lists: a first load, or a daemon that cannot say what changed.
    let notice: String?
    let changed: [EnvPolicyPreviewItem]
    let removed: [EnvPolicyPreviewItem]
    let unchanged: [EnvPolicyPreviewItem]
    let watcherLine: String?
}

/// One line of the policy sheet's "Recent" list.
struct EnvAccessRecentEntry: Equatable {
    let message: String
    let at: Date
}

// MARK: - Words

enum EnvAccessWording {

    /// The longest daemon-supplied label, focus name or id shown, in characters (grapheme clusters)…
    static let textLimit = 60
    /// …and in Unicode scalars, so one character stacked with combining marks cannot pass as short.
    static let scalarLimit = 120
    static let sheetFooter = "Nothing else is shown here on purpose: no command or query text."
    static let denyTitle = "Deny"
    static let unknownReasonWords = "the daemon gave a reason this app does not know"
    static let notASession = "not a Nostromo session"
    static let stalePreviewResult = "The file changed since this preview. Check again."
    static let invalidPreviewResult = "That preview is no longer valid. Check again."
    static let unchangedResult = "The policy was not changed. Check again."
    static let noChangeMarksNotice = "This daemon can't say what changed. Below is everything in the file, not just the changes."
    static let firstLoadNotice = "No policy is loaded now, so everything below is new."
    static let unknownChangeWords = "something this app does not know"
    /// After a label with characters outside printable ASCII, which can imitate another label.
    static let unusualCharactersMarker = " (unusual characters)"

    /// "15 minutes". Rounded up to whole minutes, so a sheet never says a tunnel closes sooner than it does.
    static func minutes(_ ttlSecs: Int) -> String {
        let n = max(1, (ttlSecs + 59) / 60)
        return n == 1 ? "1 minute" : "\(n) minutes"
    }

    /// The confirm sheet's text, or nil when the request names a class, an access or a TTL this app does
    /// not know how to say (the caller answers Deny).
    static func sheetModel(for request: EnvTunnelConfirmRequest,
                           focusName: (String) -> String?) -> EnvTunnelSheetModel? {
        guard let environment = environmentName(request.envClass),
              let access = accessName(request.access),
              request.ttlSecs > 0 else { return nil }
        let asker: String
        if let tag = request.focusTag {
            asker = plainText(focusName(tag) ?? tag)
        } else {
            asker = notASession
        }
        let closesAfter = minutes(request.ttlSecs)
        return EnvTunnelSheetModel(
            title: "Open a \(environment.lowercased()) database connection?",
            rows: [
                EnvTunnelSheetRow(label: "Environment", value: environment),
                EnvTunnelSheetRow(label: "Access", value: access),
                EnvTunnelSheetRow(label: "Database", value: plainText(request.hostClass)),
                EnvTunnelSheetRow(label: "Launcher", value: plainText(request.launcher)),
                EnvTunnelSheetRow(label: "Asked by", value: asker),
                EnvTunnelSheetRow(label: "Closes after", value: closesAfter),
            ],
            footer: sheetFooter,
            openTitle: "Open for \(closesAfter)",
            denyTitle: denyTitle,
            isProduction: request.envClass == "production")
    }

    /// How a request ended, in one line. Nil for an outcome that needs no banner (the requester or the
    /// operator went away: the sheet just closes).
    static func toast(outcome: String, request: EnvTunnelConfirmRequest) -> EnvAccessBanner? {
        guard let environment = environmentName(request.envClass) else { return nil }
        let subject = "\(environment) database connection"
        switch outcome {
        case "approved":
            // Approved, not opened: the tunnel can still fail to start (the daemon reports that separately).
            return EnvAccessBanner(message: "\(subject) approved for \(minutes(request.ttlSecs))", severity: .info)
        case "denied":
            return EnvAccessBanner(message: "\(subject) denied", severity: .info)
        case "timed_out":
            return EnvAccessBanner(message: "\(subject) timed out (no answer in 2 minutes)", severity: .warning)
        default:
            return nil
        }
    }

    /// Why a policy file was not loaded, in words. `code` is the daemon's closed `RejectReason` code.
    static func rejectReasonWords(_ code: String?) -> String {
        switch code {
        case "not_found":          return "the policy file could not be opened"
        case "not_regular_file":   return "the policy path is not a regular file"
        case "symlink":            return "the policy file is a symbolic link"
        case "owner_not_root":     return "the policy file is not owned by root"
        case "writable_by_others": return "other users can change the policy file"
        case "parent_insecure":    return "the folder holding the policy file is not secure"
        case "too_large":          return "the policy file is too large"
        case "parse_error":        return "the policy file is not valid TOML"
        case "schema_error":       return "the policy file has a wrong or missing setting"
        case "forbidden_role":     return "a tunnel uses a database role the policy forbids"
        case "production_write":   return "a production tunnel allows writing"
        default:                   return unknownReasonWords
        }
    }

    /// The policy sheet's state line. `counts` are of the policy last loaded through this app (the daemon's
    /// state frame carries none).
    static func policyStatusLine(state: EnvPolicyState?, counts: (tunnels: Int, launchers: Int)?) -> String {
        guard let state else { return "Environment policy status unknown. Choose Check for Changes\u{2026}" }
        switch state.state {
        case "loaded":
            guard let counts else { return "Environment policy loaded" }
            return "Environment policy loaded: \(countWords(counts.tunnels, "tunnel")), \(countWords(counts.launchers, "launcher"))"
        case "absent":
            return "Environment policy not loaded: no policy file is installed"
        case "rejected":
            return "Environment policy not loaded: \(rejectReasonWords(state.reason))"
        default:
            return "Environment policy not loaded: the daemon gave a state this app does not know"
        }
    }

    /// "<id> · Production · Read-only · <host_class> · 15 minutes", then whether opening it asks (when the
    /// daemon says whether its database user is read-only).
    static func previewTunnelLine(_ t: EnvPolicyPreviewTunnel) -> String {
        var parts = [previewLabel(t.id), environmentName(t.envClass) ?? "Unknown", accessName(t.access) ?? "Unknown",
                     previewLabel(t.hostClass), minutes(t.ttlSecs)]
        if let readOnly = t.readOnlyDbUser {
            let opensWithoutAsking = t.envClass == "staging" && t.access == "read" && readOnly
            parts.append(opensWithoutAsking ? "opens without asking" : "asks each time")
        }
        return parts.joined(separator: separator)
    }

    /// "<name> · can open: <id>, <id>", with " · script changed" from a daemon that sends no change marks
    /// (a newer one says so in the change line).
    static func previewLauncherLine(_ l: EnvPolicyPreviewLauncher) -> String {
        let line = "\(previewLabel(l.name))\(separator)can open: \(l.tunnels.map(previewLabel).joined(separator: ", "))"
        return l.hashChanged && l.change == nil ? "\(line)\(separator)script changed" : line
    }

    static func tunnelAspectWords(_ aspect: String) -> String {
        switch aspect {
        case "class":             return "environment"
        case "access":            return "access"
        case "read_only_db_user": return "read-only user"
        case "target":            return "where it connects"
        case "ttl":               return "time limit"
        case "launcher_set":      return "which launchers can open it"
        case "label":             return "label"
        default:                  return unknownChangeWords
        }
    }

    static func launcherAspectWords(_ aspect: String) -> String {
        switch aspect {
        case "script":  return "script"
        case "tunnels": return "tunnels it can open"
        default:        return unknownChangeWords
        }
    }

    static func previewChangeLine(_ t: EnvPolicyPreviewTunnel) -> String? {
        changeLine(t.change, aspects: t.changed.map(tunnelAspectWords))
    }

    static func previewChangeLine(_ l: EnvPolicyPreviewLauncher) -> String? {
        changeLine(l.change, aspects: l.changed.map(launcherAspectWords))
    }

    /// What a change to a tunnel means, in plain words, when it moves or loosens it.
    static func previewWarnings(_ t: EnvPolicyPreviewTunnel) -> [String] {
        guard t.change == "changed" else { return [] }
        let production = t.envClass == "production"
        let write = t.access == "write"
        let kind = production ? "production tunnel" : write ? "staging write tunnel" : "staging tunnel"
        var warnings: [String] = []
        if t.changed.contains("target") {
            warnings.append("This changes where a \(kind) connects.")
        }
        if t.changed.contains("class") {
            warnings.append(production ? "This makes a tunnel production." : "This changes a production tunnel to staging.")
        }
        if t.changed.contains("access") && write {
            warnings.append("This lets a staging tunnel write.")
        }
        if t.changed.contains("read_only_db_user") {
            if production || write {
                warnings.append("This changes the read-only user of a \(kind).")
            } else if t.readOnlyDbUser == true {
                warnings.append("This lets a staging tunnel open without asking.")
            }
        }
        return warnings
    }

    static func watcherLine(_ mode: String?) -> String? {
        switch mode {
        case nil:       return nil
        case "enforce": return "Watcher: stops AWS sessions an agent starts outside Nostromo"
        case "observe": return "Watcher: only reports AWS sessions started outside Nostromo, never stops them"
        default:        return "Watcher: a setting this app does not know"
        }
    }

    static func settingChangeLine(_ setting: String) -> String {
        switch setting {
        case "watcher":         return "Changed: watcher"
        case "forbidden_roles": return "Changed: forbidden roles"
        case "ports":           return "Changed: local port range"
        default:                return "Changed: a setting this app does not know"
        }
    }

    static func settingWarning(_ setting: String, watcher: String?) -> String? {
        switch setting {
        case "watcher" where watcher == "observe":
            return "This lets AWS sessions an agent starts outside Nostromo keep running."
        case "forbidden_roles":
            return "This changes which roles no tunnel may use."
        default:
            return nil
        }
    }

    static func unchangedSummary(_ n: Int) -> String {
        "Unchanged: \(countWords(n, "entry", plural: "entries"))"
    }

    /// The preview in the sheet's order. A daemon that sends no change marks gets the whole file under a
    /// notice saying so, never lists that look like changes.
    static func previewSections(_ p: EnvPolicyPreview) -> EnvPolicyPreviewSections {
        let tunnelItem = { (t: EnvPolicyPreviewTunnel, marked: Bool) in
            EnvPolicyPreviewItem(line: previewTunnelLine(t), changeLine: marked ? previewChangeLine(t) : nil,
                                 warnings: marked ? previewWarnings(t) : [], isProduction: t.envClass == "production")
        }
        let launcherItem = { (l: EnvPolicyPreviewLauncher, marked: Bool) in
            EnvPolicyPreviewItem(line: previewLauncherLine(l), changeLine: marked ? previewChangeLine(l) : nil,
                                 warnings: [], isProduction: false)
        }
        guard p.showsChanges else {
            return EnvPolicyPreviewSections(
                notice: noChangeMarksNotice,
                changed: p.tunnels.map { tunnelItem($0, false) } + p.launchers.map { launcherItem($0, false) },
                removed: [], unchanged: [], watcherLine: watcherLine(p.watcher))
        }
        // Anything not plainly "unchanged" (an unknown word included) is shown as a change.
        let tunnelChanged = { (t: EnvPolicyPreviewTunnel) in t.change != "unchanged" }
        let launcherChanged = { (l: EnvPolicyPreviewLauncher) in l.change != "unchanged" }
        let settings = p.settingsChanged.map { setting in
            EnvPolicyPreviewItem(line: settingChangeLine(setting), changeLine: nil,
                                 warnings: settingWarning(setting, watcher: p.watcher).map { [$0] } ?? [],
                                 isProduction: false)
        }
        return EnvPolicyPreviewSections(
            notice: p.current == "loaded" ? nil : firstLoadNotice,
            changed: p.tunnels.filter(tunnelChanged).map { tunnelItem($0, true) }
                + p.launchers.filter(launcherChanged).map { launcherItem($0, true) }
                + settings,
            removed: p.removedTunnels.map { tunnelItem($0, true) } + p.removedLaunchers.map { launcherItem($0, true) },
            unchanged: p.tunnels.filter { !tunnelChanged($0) }.map { tunnelItem($0, true) }
                + p.launchers.filter { !launcherChanged($0) }.map { launcherItem($0, true) },
            watcherLine: watcherLine(p.watcher))
    }

    /// A daemon label in the preview: `plainText`, marked when it holds anything outside printable ASCII
    /// (a lookalike of another label). The daemon's own schema allows only ASCII in ids, labels and
    /// launcher names, so the mark means an older or misbehaving daemon.
    static func previewLabel(_ raw: String) -> String {
        let unusual = raw.unicodeScalars.contains { !(0x20...0x7E).contains($0.value) }
        return unusual ? plainText(raw) + unusualCharactersMarker : plainText(raw)
    }

    /// What the file on disk is, above the preview's lists.
    static func previewHeader(_ p: EnvPolicyPreview) -> String {
        switch p.state {
        case "loaded":
            return "File on disk: \(countWords(p.tunnels.count, "tunnel")), \(countWords(p.launchers.count, "launcher"))"
        case "absent":
            return "File on disk: no policy file is installed"
        case "rejected":
            return "File on disk can't be loaded: \(rejectReasonWords(p.reason))"
        default:
            return "File on disk can't be loaded: the daemon gave a state this app does not know"
        }
    }

    /// What loading this preview does when the file on disk cannot be loaded: the daemon would apply it,
    /// which turns every tunnel off. Nil when the file is fine.
    static func previewLoadWarning(_ p: EnvPolicyPreview) -> String? {
        p.state == "loaded" ? nil : "Loading this turns every database tunnel off until a valid policy is loaded."
    }

    /// The watcher's banner. A session it only saw is never attributed to a focus.
    static func noticeText(_ n: EnvTunnelNotice, focusName: (String) -> String?) -> String {
        switch n.kind {
        case .seen:
            return "An AWS session started outside Nostromo"
        case .killed:
            let base = "Stopped an AWS session an agent started outside Nostromo"
            guard let tag = n.focusTag else { return base }
            return "\(base) (\(plainText(focusName(tag) ?? tag)))"
        }
    }

    /// A daemon-supplied label or name as plain text, on one line: control, format (zero-width,
    /// bidirectional), line- or paragraph-separator, default-ignorable and blank-looking characters removed,
    /// every run of whitespace one space, trimmed, and at most `textLimit` characters and `scalarLimit`
    /// scalars (cut at a whole character, with an ellipsis).
    static func plainText(_ text: String) -> String {
        var scalars = String.UnicodeScalarView()
        var pendingSpace = false
        for scalar in text.unicodeScalars where !isHidden(scalar) {
            if scalar.properties.isWhitespace {
                pendingSpace = !scalars.isEmpty
                continue
            }
            if pendingSpace { scalars.append(" ") }
            pendingSpace = false
            scalars.append(scalar)
        }
        let cleaned = String(scalars)
        guard cleaned.count > textLimit || cleaned.unicodeScalars.count > scalarLimit else { return cleaned }
        var kept = ""
        var keptScalars = 0
        for character in cleaned {
            let n = character.unicodeScalars.count
            guard kept.count + 1 < textLimit, keptScalars + n < scalarLimit else { break }
            kept.append(character)
            keptScalars += n
        }
        return kept.trimmingCharacters(in: .whitespaces) + "\u{2026}"
    }

    // MARK: Private

    private static let separator = " \u{00B7} "

    private static func environmentName(_ envClass: String) -> String? {
        switch envClass {
        case "production": return "Production"
        case "staging":    return "Staging"
        default:           return nil
        }
    }

    private static func accessName(_ access: String) -> String? {
        switch access {
        case "read":  return "Read-only"
        case "write": return "Read and write"
        default:      return nil
        }
    }

    private static func countWords(_ n: Int, _ noun: String, plural: String? = nil) -> String {
        n == 1 ? "1 \(noun)" : "\(n) \(plural ?? noun + "s")"
    }

    private static func changeLine(_ change: String?, aspects: [String]) -> String? {
        switch change {
        case nil, "unchanged": return nil
        case "added":          return "Added"
        case "removed":        return "Removed"
        case "changed":        return aspects.isEmpty ? "Changed" : "Changed: \(aspects.joined(separator: ", "))"
        default:               return "Changed: \(unknownChangeWords)"
        }
    }

    /// Characters that draw as nothing (or as blank space that is not whitespace), so a label could hide
    /// text or padding in them. Hangul fillers and the blank Braille pattern are not default-ignorable.
    private static let blankLooking: Set<UInt32> = [0x2800, 0x3164, 0x115F, 0x1160, 0xFFA0]

    private static func isHidden(_ scalar: Unicode.Scalar) -> Bool {
        if scalar.properties.isDefaultIgnorableCodePoint || blankLooking.contains(scalar.value) { return true }
        switch scalar.properties.generalCategory {
        case .control, .format, .lineSeparator, .paragraphSeparator:
            return true
        default:
            return false
        }
    }
}

// MARK: - Store

/// The one pending tunnel confirm request (answered at most once: an answer clears it), the policy sheet's state and the
/// watcher's recent notices.
///
/// Main thread only (it is fed from `AppStore.handle` and called from AppKit actions).
final class EnvAccessStore {
    static let shared = EnvAccessStore()

    /// How long the confirm sheet must be on screen before Open can count.
    static let openDelay: TimeInterval = 1
    /// How many notices "Recent" keeps.
    static let recentCapacity = 20

    /// What `present` decided about a confirm frame.
    enum Presentation: Equatable {
        case sheet(EnvTunnelSheetModel)
        /// Answered Deny; nothing to show.
        case refused
    }

    /// Sends one frame to the daemon (`AppStore` points it at the client; dropped when not connected).
    var transport: (EnvAccessClientMessage) -> Void
    /// Fires after any state the policy sheet shows changes.
    let changes = PassthroughSubject<Void, Never>()

    private(set) var pendingRequestId: String?
    private(set) var policyState: EnvPolicyState?
    private(set) var preview: EnvPolicyPreview?
    private(set) var policyResult: String?
    private(set) var recent: [EnvAccessRecentEntry] = []

    private let now: () -> Date
    private var shownAt: Date?
    /// When the sheet's window last became key: the delay starts over, so a click that only brought the
    /// window forward cannot be followed at once by one on Open.
    private var keySince: Date?
    /// Requests the sheet showed, kept until the daemon resolves them (for the banner's wording).
    private var shown: [String: EnvTunnelConfirmRequest] = [:]
    private var loadedCounts: (tunnels: Int, launchers: Int)?
    /// The preview a Load was sent for, until the daemon replies: its counts become the loaded counts, and
    /// a second Load for it is not sent.
    private var confirming: EnvPolicyPreview?

    init(transport: @escaping (EnvAccessClientMessage) -> Void = { _ in },
         now: @escaping () -> Date = { Date() }) {
        self.transport = transport
        self.now = now
    }

    var policyStatusLine: String {
        EnvAccessWording.policyStatusLine(state: policyState, counts: loadedCounts)
    }

    // MARK: - Confirm requests

    /// A confirm frame arrived. A request that can be shown becomes the pending one and the sheet's model
    /// comes back; every other frame (and a second request while one is pending) is answered Deny at once.
    func present(_ frame: EnvTunnelConfirmFrame, focusName: (String) -> String?) -> Presentation {
        switch frame {
        case .malformed(let requestId):
            sendDeny(requestId)
            return .refused
        case .request(let request):
            guard pendingRequestId == nil, let model = EnvAccessWording.sheetModel(for: request, focusName: focusName) else {
                sendDeny(request.requestId)
                return .refused
            }
            pendingRequestId = request.requestId
            shownAt = now()
            keySince = nil
            shown[request.requestId] = request
            return .sheet(model)
        }
    }

    /// Whether a click on Open may count now: its window is key, and `openDelay` has passed since the sheet
    /// appeared and since its window last became key.
    func canOpen(windowIsKey: Bool) -> Bool {
        guard windowIsKey, pendingRequestId != nil, let shownAt else { return false }
        return now().timeIntervalSince(max(shownAt, keySince ?? shownAt)) >= Self.openDelay
    }

    /// The sheet's window became key (the person came back to the app, or the sheet just appeared).
    func windowBecameKey() {
        guard pendingRequestId != nil else { return }
        keySince = now()
    }

    /// Approve the pending request. Sends nothing unless it is the pending one (so never a second answer)
    /// and `canOpen(windowIsKey:)` holds.
    @discardableResult
    func open(requestId: String, windowIsKey: Bool) -> Bool {
        guard pendingRequestId == requestId, canOpen(windowIsKey: windowIsKey) else { return false }
        pendingRequestId = nil
        transport(.confirmAnswer(requestId: requestId, approve: true))
        return true
    }

    /// Deny the pending request, once. Also what closing the sheet, Escape and Return do.
    @discardableResult
    func deny(requestId: String) -> Bool {
        guard pendingRequestId == requestId else { return false }
        pendingRequestId = nil
        sendDeny(requestId)
        return true
    }

    /// The daemon says the request is over. The banner is for a request the sheet showed.
    func resolve(_ resolved: EnvTunnelResolved) -> EnvAccessBanner? {
        if pendingRequestId == resolved.requestId { pendingRequestId = nil }
        guard let request = shown.removeValue(forKey: resolved.requestId) else { return nil }
        return EnvAccessWording.toast(outcome: resolved.outcome, request: request)
    }

    /// The connection dropped: the daemon forgot the request, so there is nothing left to answer.
    ///
    /// What the policy sheet knew is the old daemon's too (a restart reads the file again), so it goes as well.
    func connectionLost() {
        pendingRequestId = nil
        shown.removeAll()
        policyState = nil
        preview = nil
        policyResult = nil
        loadedCounts = nil
        confirming = nil
        changes.send()
    }

    // MARK: - Policy

    /// Ask for a fresh preview. The old one goes at once: Load only ever acts on a preview the person was
    /// shown, and the reply replaces it.
    func checkForChanges() {
        policyResult = nil
        preview = nil
        transport(.policyReloadPreview)
        changes.send()
    }

    func receive(preview: EnvPolicyPreview) {
        self.preview = preview
        policyResult = nil
        changes.send()
    }

    /// Whether a Load has been sent and the daemon has not replied.
    var isLoading: Bool { confirming != nil }

    /// Ask the daemon to load the previewed policy. `previewId` is the preview the person was looking at:
    /// nothing is sent if the store holds another one now, or a Load is already out.
    @discardableResult
    func load(previewId: String) -> Bool {
        guard let preview, preview.previewId == previewId, confirming == nil else { return false }
        confirming = preview
        transport(.policyReloadConfirm(previewId: preview.previewId))
        changes.send()
        return true
    }

    @discardableResult
    func load() -> Bool {
        guard let preview else { return false }
        return load(previewId: preview.previewId)
    }

    func keepCurrent() {
        preview = nil
        changes.send()
    }

    /// The reply to a reload confirm: the policy the daemon holds now, and why a confirm changed nothing.
    func receive(policyState state: EnvPolicyState) {
        policyState = state
        switch state.refused {
        case nil:
            if let confirmed = confirming { loadedCounts = (confirmed.tunnels.count, confirmed.launchers.count) }
            policyResult = policyStatusLine
        case "preview_stale":
            policyResult = EnvAccessWording.stalePreviewResult
        case "preview_unknown", "preview_expired":
            policyResult = EnvAccessWording.invalidPreviewResult
        default:
            policyResult = EnvAccessWording.unchangedResult
        }
        preview = nil
        confirming = nil
        changes.send()
    }

    // MARK: - Watcher notices

    /// Add a notice to "Recent" (newest first, `recentCapacity` kept) and return its banner.
    @discardableResult
    func record(_ notice: EnvTunnelNotice, focusName: (String) -> String?) -> EnvAccessBanner {
        let message = EnvAccessWording.noticeText(notice, focusName: focusName)
        recent.insert(EnvAccessRecentEntry(message: message, at: now()), at: 0)
        if recent.count > Self.recentCapacity { recent.removeLast(recent.count - Self.recentCapacity) }
        changes.send()
        return EnvAccessBanner(message: message, severity: notice.kind == .killed ? .warning : .info)
    }

    // MARK: - Private

    private func sendDeny(_ requestId: String) {
        transport(.confirmAnswer(requestId: requestId, approve: false))
    }
}
