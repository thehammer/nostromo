import AppKit

/// A findable thing on screen: a real NSView, or an accessibility element inside a SwiftUI hosting
/// view (SwiftUI draws its own text, so there is no NSView to find: only its accessibility tree knows
/// what is shown).
struct AppControlHit {
    let cls: String
    let text: String?
    let rectInWindow: NSRect      // AppKit window coordinates (bottom-left origin)
}

/// What `AppControlServer`'s `tree`, `find` and `ax` read out of the accessibility tree. Split out of
/// the server so the test target can run it over its own views.
///
/// Everything here reads `accessibilityLabel`, `accessibilityTitle` and `accessibilityValue`, so a
/// view that puts private text in its accessibility value hands it to app-control. A terminal view
/// must therefore not (`TerminalScreenAccess`): an agent may read a terminal's screen only through
/// `nostromo_read_terminal_screen`, which follows and redacts.
enum AppControlAX {

    /// What app-control reads in place of a staging drawer in the real app. What an agent staged for a
    /// person (commands, notes) is read only through the drawer on screen, never through the tools that
    /// read views: the same rule as a terminal's screen (SR7).
    static let stagedHiddenText = "staged commands hidden from app-control"

    /// What app-control reads in place of the Perri review side pane (SR7): tab titles, the host and path
    /// and the notices are never read from a view.
    static let reviewPaneHiddenText = "review pane hidden from app-control"

    /// What app-control reads in place of a command's output in the Run Command sheet and of a result
    /// card's command, directory and output: the same fixed text for all of them.
    static let runOutputHiddenText = RunOutputView.hiddenText

    /// What app-control reads in place of the Fred Slack tab and a Slack conversation (message text, sender and
    /// conversation names, file names and the Ask Fred prompt): another person's words, for the person at
    /// the keyboard only.
    static let slackHiddenText = "slack hidden from app-control"

    /// Whether `view` itself is the root of a withheld region (not merely inside one).
    static func isWithheldRoot(_ view: NSView) -> Bool {
        view is FredSlackTabView || view is FredSlackConversationView
            || view is StagingDrawerView || view is StagingConfirmContentView || view is ReviewSidePaneView
            || view is RunOutputView || view is RunCardRedactedView || view is CommandRunIconView
            || view is CommandOfferOutcomeView || view is CommandOfferHintBubbleView
    }

    /// Whether `view` is left out of app-control's reads altogether, with no placeholder: a card's outcome
    /// container (`CommandOfferOutcomeView`) and its hint bubble (`CommandOfferHintBubbleView`). A fixed entry that appears only once something happened would
    /// itself tell an agent that its offer was acted on; absent always, it tells nothing. (A QA build reads it.)
    static func isOmitted(_ view: NSView, allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> Bool {
        !allowsSynthetic && (view is CommandOfferOutcomeView || view is CommandOfferHintBubbleView)
    }

    /// The one fixed entry a withheld region reads as.
    static func withheldText(for view: NSView) -> String {
        var current: NSView? = view
        while let v = current {
            if v is ReviewSidePaneView { return reviewPaneHiddenText }
            if v is FredSlackTabView || v is FredSlackConversationView { return slackHiddenText }
            if v is RunOutputView || v is RunCardRedactedView || v is CommandRunIconView || v is CommandOfferOutcomeView
                || v is CommandOfferHintBubbleView {
                return runOutputHiddenText
            }
            current = v.superview
        }
        return stagedHiddenText
    }

    /// Whether `view` is a staging drawer or a confirm sheet's content (the sheet is its own window), or inside
    /// one, and app-control must not read it: the real app
    /// (`allowsSynthetic` false). A QA build keeps the rows readable for the live QA script.
    static func isWithheld(_ view: NSView, allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> Bool {
        guard !allowsSynthetic else { return false }
        var current: NSView? = view
        while let candidate = current {
            if isWithheldRoot(candidate) { return true }
            current = candidate.superview
        }
        return false
    }

    /// The nearest view at or above `view` that app-control may name: `view` itself unless it is omitted or
    /// withheld (or inside a withheld root), else its nearest ancestor that is not. Nothing at or below a
    /// withheld root is ever named by a reply that reports views under a point or along a responder chain
    /// (`hittest`, `click`, `drag`, `drop`, first responders); nil when every ancestor is withheld.
    static func reportable(_ view: NSView?, allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> NSView? {
        var current = view
        while let v = current, isOmitted(v, allowsSynthetic: allowsSynthetic) || isWithheld(v, allowsSynthetic: allowsSynthetic) {
            // A window whose own content is withheld (a confirm sheet) names nothing: never climb into AppKit's frame view.
            if v === v.window?.contentView { return nil }
            current = v.superview
        }
        return current
    }

    /// The first view at or below `root` (depth first) that `matches`, never looking at or into an omitted or
    /// withheld subtree: a view there is "not found", exactly as if it did not exist. The one walker for any
    /// command that searches views by class, identifier, title or role (`ax`); a search that walks
    /// `subviews` itself can name a withheld view, so do not write one.
    static func firstReportableView(from root: NSView, allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic,
                                    where matches: (NSView) -> Bool) -> NSView? {
        if isOmitted(root, allowsSynthetic: allowsSynthetic) || isWithheld(root, allowsSynthetic: allowsSynthetic) { return nil }
        if matches(root) { return root }
        for sub in root.subviews {
            if let found = firstReportableView(from: sub, allowsSynthetic: allowsSynthetic, where: matches) { return found }
        }
        return nil
    }

    /// The view `ax --class` dumps: the first reportable view whose class name contains `needle` (lowercase).
    /// Throws the one "not found" reply, the same for a class that does not exist and for one that only a
    /// withheld or omitted subtree holds.
    static func axTarget(classContaining needle: String, in w: NSWindow,
                         allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) throws -> NSView {
        let target = w.contentView.flatMap { cv in
            firstReportableView(from: cv, allowsSynthetic: allowsSynthetic) {
                String(describing: type(of: $0)).lowercased().contains(needle)
            }
        }
        guard let target else { throw AppControlError.notFound("no view with class containing \(needle)") }
        return target
    }

    /// Views and accessibility elements in `w` whose text, tooltip, label or class name contains `needle`
    /// (lowercase), for `find`. A withheld root reads as its one fixed entry (when that text matches); nothing
    /// at or below it, and nothing omitted, is named.
    static func matches(_ needle: String, in w: NSWindow,
                        allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> [AppControlHit] {
        var out: [AppControlHit] = []
        func walk(_ v: NSView) {
            if v.isHidden { return }
            if isOmitted(v, allowsSynthetic: allowsSynthetic) { return }
            if isWithheldRoot(v), isWithheld(v, allowsSynthetic: allowsSynthetic) {
                if v.window != nil, withheldText(for: v).contains(needle) {
                    out.append(AppControlHit(cls: String(describing: type(of: v)), text: withheldText(for: v),
                                             rectInWindow: v.convert(v.bounds, to: nil)))
                }
                return
            }
            let text = self.text(of: v, allowsSynthetic: allowsSynthetic)
            let hay = [text, v.toolTip, v.accessibilityLabel(), String(describing: type(of: v))]
                .compactMap { $0?.lowercased() }
            if v.window != nil, hay.contains(where: { $0.contains(needle) }) {
                out.append(AppControlHit(cls: String(describing: type(of: v)), text: text,
                                         rectInWindow: v.convert(v.bounds, to: nil)))
            }
            if String(describing: type(of: v)).contains("HostingView") {
                out += hits(under: v, in: w, allowsSynthetic: allowsSynthetic)
                    .filter { $0.text?.lowercased().contains(needle) == true }
            }
            v.subviews.forEach(walk)
        }
        if let cv = w.contentView { walk(cv) }
        return out
    }

    /// The class name a reply may give for `view` (see `reportable`), or "none".
    static func reportableClassName(_ view: NSView?, allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> String {
        reportable(view, allowsSynthetic: allowsSynthetic).map { String(describing: type(of: $0)) } ?? "none"
    }

    /// The `hit` a `click` or `drag` reply names for the window point `point` (window coordinates): the view
    /// there as `reportable` allows, or "none". Both replies come from here.
    static func hitReply(in window: NSWindow, at point: NSPoint,
                         allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> String {
        let hit = window.contentView.flatMap { $0.hitTest($0.convert(point, from: nil)) }
        return reportableClassName(hit, allowsSynthetic: allowsSynthetic)
    }

    /// The class name a reply may give for a responder: a view goes through `reportable`.
    static func reportableClassName(ofResponder responder: NSResponder?,
                                    allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> String {
        guard let responder else { return "none" }
        if let view = responder as? NSView { return reportableClassName(view, allowsSynthetic: allowsSynthetic) }
        return String(describing: type(of: responder))
    }

    /// The text a view shows (a text field, button or text view), cut at 160 characters. Nil for a view that
    /// is, or is inside, a staging drawer in the real app: staged commands are never read from a view,
    /// whichever tool asks (`isWithheld`).
    static func text(of view: NSView, allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> String? {
        if isWithheld(view, allowsSynthetic: allowsSynthetic) { return nil }
        var s: String?
        if let f = view as? NSTextField { s = f.stringValue }
        else if let b = view as? NSButton { s = b.title }
        else if let t = view as? NSTextView { s = t.string }
        guard var out = s, !out.isEmpty else { return nil }
        if out.count > 160 { out = String(out.prefix(160)) + "…" }
        return out
    }

    /// Read an accessibility property from an element that may not formally
    /// conform to `NSAccessibilityProtocol` (AppKit's `NSOutlineRow` row proxies
    /// do not), via KVC on the getter of the same name.
    static func value(_ e: AnyObject, _ key: String) -> Any? {
        guard let o = e as? NSObject, o.responds(to: Selector(key)) else { return nil }
        return o.value(forKey: key)
    }

    /// Accessibility elements under `view`, depth-limited, as hits.
    static func hits(under view: NSView, in w: NSWindow,
                     allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> [AppControlHit] {
        var out: [AppControlHit] = []
        func walk(_ element: AnyObject, depth: Int) {
            guard depth < 14 else { return }
            if let omitted = element as? NSView, isOmitted(omitted, allowsSynthetic: allowsSynthetic) { return }
            let frame = (value(element, "accessibilityFrame") as? NSValue)?.rectValue ?? .zero
            if let drawer = element as? NSView, isWithheld(drawer, allowsSynthetic: allowsSynthetic) {
                let fixed = withheldText(for: drawer)
                // One fixed entry; nothing below it is read.
                let winFrame = w.convertFromScreen(frame)
                if winFrame.width > 0, winFrame.height > 0 {
                    out.append(AppControlHit(cls: "ax:AXGroup", text: fixed, rectInWindow: winFrame))
                }
                return
            }
            let strings = ["accessibilityLabel", "accessibilityTitle", "accessibilityValue"]
                .compactMap { value(element, $0) as? String }.filter { !$0.isEmpty }
            let winFrame = w.convertFromScreen(frame)
            if !strings.isEmpty, winFrame.width > 0, winFrame.height > 0 {
                let role = (value(element, "accessibilityRole") as? String) ?? "AXElement"
                out.append(AppControlHit(cls: "ax:" + role, text: strings.joined(separator: " — "), rectInWindow: winFrame))
            }
            for child in (value(element, "accessibilityChildren") as? [AnyObject]) ?? [] { walk(child, depth: depth + 1) }
        }
        if isOmitted(view, allowsSynthetic: allowsSynthetic) { return [] }
        if isWithheld(view, allowsSynthetic: allowsSynthetic) {
            let frame = w.convertFromScreen(view.accessibilityFrame())
            return frame.width > 0 && frame.height > 0
                ? [AppControlHit(cls: "ax:AXGroup", text: withheldText(for: view), rectInWindow: frame)] : []
        }
        for child in view.accessibilityChildren() ?? [] { if let c = child as AnyObject? { walk(c, depth: 0) } }
        return out
    }

    /// The raw accessibility tree under `element` (type, role, label, value, children), as `ax` prints it.
    static func dump(_ e: Any, _ d: Int, allowsSynthetic: Bool = SyntheticInputGate.allowsSynthetic) -> [String: Any] {
        if let view = e as? NSView, isWithheld(view, allowsSynthetic: allowsSynthetic) {
            return ["type": String(describing: Swift.type(of: view)),
                    "role": NSAccessibility.Role.group.rawValue, "label": withheldText(for: view)]
        }
        guard let ax = e as? NSAccessibilityProtocol else { return ["raw": "\(e)"] }
        var n: [String: Any] = ["type": "\(Swift.type(of: ax))", "role": ax.accessibilityRole()?.rawValue ?? ""]
        if let l = ax.accessibilityLabel() { n["label"] = l }
        if let v = ax.accessibilityValue() as? String { n["value"] = v }
        if d < 6 {
            n["children"] = (ax.accessibilityChildren() ?? [])
                .filter { child in !((child as? NSView).map { isOmitted($0, allowsSynthetic: allowsSynthetic) } ?? false) }
                .map { dump($0, d + 1, allowsSynthetic: allowsSynthetic) }
        }
        return n
    }
}
