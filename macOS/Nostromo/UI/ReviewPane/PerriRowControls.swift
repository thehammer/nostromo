import SwiftUI
import NostromoKit

/// What a queue row's side-pane controls do. Injected by `DynamicFocusView.makeLeafView` for Perri
/// focuses only; nil elsewhere, so other panes and iOS are unchanged.
struct PerriRowActions {
    var openConversation: (_ repo: String, _ number: Int) -> Void
    var openDiff: (_ repo: String, _ number: Int) -> Void
    /// Opens the Jira ticket `key` for this PR; `order` is its position in the row's keys.
    var openTicket: (_ repo: String, _ number: Int, _ key: String, _ order: Int) -> Void = { _, _, _, _ in }
    /// The Jira site (bare host) ticket controls open on; nil draws none.
    var jiraSite: () -> String? = { AppStore.shared.perriJiraSite }
    /// Draws the controls on this PR's row as if the pointer were over it. For tests only: a real
    /// pointer cannot be delivered to a window parked off screen in CI.
    var hoverOverride: Int? = nil
    /// What the curated queue's actions do (Defer, Ignore, Hold, Show in Needs you, History).
    var queue: PerriQueueActions = .live
}

/// What the curated queue's actions do, injected so tests see the calls and fix the clock and zone.
struct PerriQueueActions {
    /// Sends one `perri_queue_act`; the completion gets the daemon's answer.
    var act: (ClientPerriQueueAct, @escaping (PerriQueueActOutcome) -> Void) -> Void
    /// Asks for one PR's history, newest first.
    var history: (_ repo: String, _ number: Int, _ done: @escaping (PerriQueueHistoryOutcome) -> Void) -> Void
    var copyLink: (String) -> Void
    var now: () -> Date = { Date() }
    var zone: () -> TimeZone = { .current }
    /// What "Couldn't reach <primary>" names.
    var primaryName: String = "your main Mac"
    /// Where open and closed blocks and the import notice are remembered, per Mac.
    var defaults: UserDefaults = .standard

    var calendar: Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone()
        return calendar
    }

    static let live = PerriQueueActions(
        act: { msg, done in AppStore.shared.perriQueueAct(msg, completion: done) },
        history: { repo, number, done in AppStore.shared.perriQueueHistory(repo: repo, number: number, completion: done) },
        copyLink: { link in
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(link, forType: .string)
        })
}

extension PerriRowActions {
    /// Controls that open tabs in `pane`. The ticket control opens `https://<site>/browse/<KEY>` on the
    /// configured Jira site, and nothing when there is no site or the key is malformed.
    static func opening(in pane: ReviewPaneModel,
                        jiraSite: @escaping () -> String? = { AppStore.shared.perriJiraSite }) -> PerriRowActions {
        PerriRowActions(
            openConversation: { repo, number in
                let pr = ReviewPR(repo: repo, number: number)
                if pr.conversationURL != nil { pane.open(pr: pr, target: .conversation) }
            },
            openDiff: { repo, number in
                let pr = ReviewPR(repo: repo, number: number)
                if pr.diffURL != nil { pane.open(pr: pr, target: .diff) }
            },
            openTicket: { repo, number, key, order in
                let pr = ReviewPR(repo: repo, number: number)
                guard pr.conversationURL != nil, let site = jiraSite(),
                      let url = ReviewPR.ticketURL(site: site, key: key) else { return }
                pane.open(pr: pr, target: .ticket(key), url: url, ticketOrder: order)
            },
            jiraSite: jiraSite)
    }
}

/// The PR a focus is reviewing right now when it is not in the queue ("Reviewing #N").
struct ReviewingPR: Equatable {
    let repo: String
    let number: Int
    let title: String
}

/// The ticket keys a row may offer: none unless a Jira site is configured.
func perriTicketKeys(_ tickets: [String], actions: PerriRowActions) -> [String] {
    actions.jiraSite() == nil ? [] : TicketKeys.sanitize(tickets)
}

private struct PerriControlsPunchHole: EnvironmentKey { static let defaultValue = false }
extension EnvironmentValues {
    /// True inside the hidden copy `hidingBehindControls` lays out: the controls draw nothing, and their
    /// backing is a hole.
    fileprivate var perriControlsPunchHole: Bool {
        get { self[PerriControlsPunchHole.self] }
        set { self[PerriControlsPunchHole.self] = newValue }
    }
}

extension View {
    /// Cuts a hole out of this view's bottom-trailing corner exactly where `controls` draw their backing (the
    /// buttons and the 3 pt around them), so the row's second line is not visible around their translucent
    /// surroundings. The hole comes from a copy of `controls` laid out in the same pass (nothing is measured and
    /// fed back, so there is no frame in which the text shows). It is the copy's backing, not its whole frame:
    /// the controls' minimum-width frame is wider than the buttons and must not cut into the row's title.
    /// An empty builder (`if` false): no hole.
    func hidingBehindControls<Controls: View>(@ViewBuilder _ controls: () -> Controls) -> some View {
        // The copy only shapes the hole: it must never take a click or be read by VoiceOver.
        let copy = controls().environment(\.perriControlsPunchHole, true)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
        return mask {
            Rectangle()
                .overlay(alignment: .bottomTrailing) { copy }
                .compositingGroup()
        }
    }
}

/// The Conversation and Diff buttons for one PR. Sibling views above the row's own button: pressing one
/// opens a tab and never runs the row's `onLoad`.
struct PerriRowControls: View {
    let repo: String
    let number: Int
    let actions: PerriRowActions
    /// Detected ticket keys; drawn only when a Jira site is configured.
    var tickets: [String] = []
    /// Clear: the controls sit over the row's second line without moving anything, and the row hides the
    /// text beneath them (`View.hidingBehindControls`) instead of the controls painting an opaque patch over
    /// the pane's wash.
    var backing: Color = .clear

    static let conversationLabel = "Conversation"
    static let diffLabel = "Diff"

    @Environment(\.perriControlsPunchHole) private var punchesHole

    private var ticketKeys: [String] { perriTicketKeys(tickets, actions: actions) }

    /// The label on the first ticket's button.
    static func ticketLabel(_ key: String) -> String { "Ticket \(key)" }
    /// The disclosure's label for `count` further tickets.
    static func moreLabel(_ count: Int) -> String { "\(count) more ticket\(count == 1 ? "" : "s")" }

    @ViewBuilder
    private var behind: some View {
        if punchesHole { Rectangle().blendMode(.destinationOut) } else { backing }
    }

    var body: some View {
        ViewThatFits(in: .horizontal) {
            labelled
            iconOnly
        }
        .padding(.trailing, 4)
        .padding(.bottom, 3)
    }

    private var labelled: some View {
        HStack(spacing: 4) {
            button(Self.conversationLabel, symbol: "bubble.left", showsText: true) { actions.openConversation(repo, number) }
            button(Self.diffLabel, symbol: "doc.plaintext", showsText: true) { actions.openDiff(repo, number) }
            ticketControls(showsText: true)
        }
        .opacity(punchesHole ? 0 : 1)
        .padding(3)
        .background(behind)
        // Needs room: below ~290 pt of row (more with a ticket) the icon buttons are used instead.
        .frame(minWidth: 290 + (ticketKeys.isEmpty ? 0 : 130) + (ticketKeys.count > 1 ? 36 : 0),
               alignment: .trailing)
    }

    private var iconOnly: some View {
        HStack(spacing: 4) {
            button(Self.conversationLabel, symbol: "bubble.left", showsText: false) { actions.openConversation(repo, number) }
            button(Self.diffLabel, symbol: "doc.plaintext", showsText: false) { actions.openDiff(repo, number) }
            ticketControls(showsText: false)
        }
        .opacity(punchesHole ? 0 : 1)
        .padding(3)
        .background(behind)
    }

    /// **Ticket KEY** for the first key, and a `+N` menu for the rest.
    @ViewBuilder
    private func ticketControls(showsText: Bool) -> some View {
        if let first = ticketKeys.first {
            button(Self.ticketLabel(first), symbol: "ticket", showsText: showsText,
                   help: "Ticket \(first) in the side pane",
                   accessibility: "Open ticket \(first)") { actions.openTicket(repo, number, first, 0) }
            let rest = Array(ticketKeys.dropFirst())
            if !rest.isEmpty {
                // The chip is drawn here (a menu style may restyle its label); an invisible menu sits over it.
                Text("+\(rest.count)")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundColor(Color(white: 0.92))
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(RoundedRectangle(cornerRadius: 4).fill(Color(white: 0.24)))
                    .accessibilityHidden(true)
                    .overlay {
                        Menu {
                            ForEach(Array(rest.enumerated()), id: \.element) { offset, key in
                                Button("Open ticket \(key)") { actions.openTicket(repo, number, key, offset + 1) }
                            }
                        } label: {
                            Color.clear
                        }
                        .menuStyle(.borderlessButton)
                        .menuIndicator(.hidden)
                        .accessibilityLabel(Self.moreLabel(rest.count))
                    }
                    .help(Self.moreLabel(rest.count))
            }
        }
    }

    private func button(_ title: String, symbol: String, showsText: Bool,
                        help: String? = nil, accessibility: String? = nil,
                        action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 3) {
                Image(systemName: symbol).font(.system(size: 10))
                if showsText { Text(title).font(.system(size: 10, weight: .medium)).lineLimit(1).fixedSize() }
            }
            .foregroundColor(Color(white: 0.92))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(RoundedRectangle(cornerRadius: 4).fill(Color(white: 0.24)))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(help ?? "\(title == Self.diffLabel ? "Diff" : "Conversation") for #\(number) in the side pane")
        .accessibilityLabel(accessibility ?? (title == Self.diffLabel ? "Open diff for pull request \(number)"
                                                    : "Open conversation for pull request \(number) in side pane"))
    }
}

/// A queue row with the side-pane controls drawn over it on the marked and hovered row. The controls
/// are an overlay: no row's height or position changes. Every row exposes both as accessibility actions
/// whether drawn or not.
struct PerriQueueRow: View {
    let model: PerriPRRowModel
    let repo: String
    let number: Int
    let actions: PerriRowActions
    var tickets: [String] = []
    let onLoad: () -> Void
    @State private var hovered = false

    private var showsControls: Bool { model.marked || hovered || actions.hoverOverride == number }

    private var controls: PerriRowControls {
        PerriRowControls(repo: repo, number: number, actions: actions, tickets: tickets)
    }

    var body: some View {
        NostromoKit.PerriPRRow(model: model, onLoad: onLoad, onClear: {})
            .hidingBehindControls { if showsControls { controls } }
            .overlay(alignment: .bottomTrailing) {
                if showsControls { controls }
            }
            .onHover { hovered = $0 }
            .accessibilityElement(children: .contain)
            .accessibilityAction(named: Text("Open conversation for pull request \(number) in side pane")) {
                actions.openConversation(repo, number)
            }
            .accessibilityAction(named: Text("Open diff for pull request \(number)")) {
                actions.openDiff(repo, number)
            }
            .accessibilityActions {
                ForEach(Array(perriTicketKeys(tickets, actions: actions).enumerated()), id: \.element) { offset, key in
                    Button("Open ticket \(key)") { actions.openTicket(repo, number, key, offset) }
                }
            }
    }
}

/// The "Reviewing #N" row at the top of the queue when the pin is not in it.
struct PerriReviewingRow: View {
    let reviewing: ReviewingPR
    let actions: PerriRowActions
    /// From the matching queue item when there is one, else none.
    var tickets: [String] = []

    private var controls: PerriRowControls {
        PerriRowControls(repo: reviewing.repo, number: reviewing.number, actions: actions, tickets: tickets)
    }

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Reviewing #\(reviewing.number)")
                    .font(.headline)
                Text("\(reviewing.repo) • \(reviewing.title)")
                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer()
        }
        .padding(.vertical, 4).padding(.leading, 4)
        .hidingBehindControls { controls }
        .background(Color.accentColor.opacity(0.16))
        .clipShape(RoundedRectangle(cornerRadius: 4))
        .overlay(alignment: .bottomTrailing) { controls }
        .accessibilityElement(children: .contain)
        .accessibilityActions {
            ForEach(Array(perriTicketKeys(tickets, actions: actions).enumerated()), id: \.element) { offset, key in
                Button("Open ticket \(key)") { actions.openTicket(reviewing.repo, reviewing.number, key, offset) }
            }
        }
    }
}

// MARK: - The curated queue's row

/// A row of the curated Perri queue: number, title, author, the reason chip, the check glyph, the bump's
/// size, and for a hidden row who parked it and when it comes back. Hovering draws the side-pane
/// controls (bottom) and the curation buttons (top); every action is also a named accessibility action.
struct PerriCuratedRow: View {
    let item: PrListItemModel
    let text: PerriQueueRowText
    let marked: Bool
    let actions: PerriRowActions
    /// The write actions this row offers on hover (empty with the store off, and on a Checks row).
    let hoverActions: [PerriQueueAction]
    /// Every action this row offers, for VoiceOver.
    let allActions: [PerriQueueAction]
    let onLoad: () -> Void
    let onAction: (PerriQueueAction) -> Void
    @State private var hovered = false

    private var showsControls: Bool { marked || hovered || actions.hoverOverride == item.number }

    private var controls: PerriRowControls {
        PerriRowControls(repo: item.repo, number: item.number, actions: actions, tickets: item.tickets)
    }

    var body: some View {
        Button(action: onLoad) { content.contentShape(Rectangle()) }
            .buttonStyle(.plain)
            .hidingBehindControls { if showsControls { controls } }
            .overlay(alignment: .bottomTrailing) { if showsControls { controls } }
            .overlay(alignment: .topTrailing) {
                if hovered || actions.hoverOverride == item.number {
                    PerriCurationButtons(number: item.number, actions: hoverActions, onAction: onAction)
                }
            }
            .onHover { hovered = $0 }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(text.spoken)
            .accessibilityAction(named: Text("Open conversation for pull request \(item.number) in side pane")) {
                actions.openConversation(item.repo, item.number)
            }
            .accessibilityAction(named: Text("Open diff for pull request \(item.number)")) {
                actions.openDiff(item.repo, item.number)
            }
            .accessibilityActions {
                ForEach(Array(allActions.enumerated()), id: \.offset) { _, action in
                    Button(PerriQueueWording.actionName(action)) { onAction(action) }
                }
            }
    }

    private var content: some View {
        HStack(alignment: .top, spacing: 8) {
            Circle().fill(ciColor).frame(width: 10, height: 10).padding(.top, 4)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text("#\(item.number)")
                        .font(.system(size: 11, weight: .regular, design: .monospaced))
                        .foregroundStyle(.secondary)
                    Text(text.title).font(.headline).lineLimit(2)
                    if let bump = text.bump {
                        Text(bump).font(.caption2).foregroundStyle(.secondary)
                    }
                }
                Text(text.subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                Text(text.chip)
                    .font(.caption2)
                    .padding(.horizontal, 6).padding(.vertical, 2)
                    .background(Color.accentColor.opacity(0.15))
                    .clipShape(Capsule())
                if let line = text.hiddenLine {
                    Text(line).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                }
                if let note = text.note {
                    Text(note).font(.caption).italic().foregroundStyle(.secondary).lineLimit(2)
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.vertical, 4)
        .padding(.leading, 4)
        .background(marked ? Color.accentColor.opacity(0.16) : Color.clear)
        .clipShape(RoundedRectangle(cornerRadius: 4))
    }

    private var ciColor: Color {
        switch item.ciState {
        case .success: return .green
        case .pending: return .orange
        case .failure: return .red
        case .unknown: return .gray
        }
    }
}

/// Defer, Ignore, Hold (or Show in Needs you) on a hovered row.
struct PerriCurationButtons: View {
    let number: Int
    let actions: [PerriQueueAction]
    let onAction: (PerriQueueAction) -> Void

    var body: some View {
        if !actions.isEmpty {
            HStack(spacing: 4) {
                ForEach(Array(actions.enumerated()), id: \.offset) { _, action in
                    Button { onAction(action) } label: {
                        Text(Self.label(action))
                            .font(.system(size: 10, weight: .medium))
                            .lineLimit(1).fixedSize()
                            .foregroundColor(Color(white: 0.92))
                            .padding(.horizontal, 6).padding(.vertical, 2)
                            .background(RoundedRectangle(cornerRadius: 4).fill(Color(white: 0.24)))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .help("\(PerriQueueWording.actionName(action)) for #\(number)")
                    .accessibilityLabel("\(PerriQueueWording.actionName(action)) pull request \(number)")
                }
            }
            .padding(3)
            .background(Color(nsColor: .windowBackgroundColor).opacity(0.9))
            .padding(.trailing, 4)
        }
    }

    /// The button's text: the action's name without the ellipsis the menu carries.
    static func label(_ action: PerriQueueAction) -> String {
        PerriQueueWording.actionName(action).replacingOccurrences(of: "…", with: "")
    }
}
