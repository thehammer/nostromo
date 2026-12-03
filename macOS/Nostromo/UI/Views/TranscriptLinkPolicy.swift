import Foundation

/// What the app does with a link in the conversation: an agent's prose or the operator's own message.
///
/// Only `https:`, `http:` and `mailto:` ever open; every other scheme (`file:`, `javascript:`, `ssh:`,
/// `vscode:`, `data:`, an app scheme, a relative link) is text. Document panes keep their own, narrower
/// contract in `DocumentLinkPolicy` (https only, plus their action scheme).
///
/// Foundation-only logic, so the host-less `NostromoTests` bundle can test it directly.
enum TranscriptLinkPolicy {

    enum Disposition: Equatable {
        /// Open this URL in the default browser or mail program.
        case open(URL)
        /// Not a link: render as text, never open.
        case ignore
    }

    /// A bare URL or email address found in text: its UTF-16 range and the link target.
    typealias Detected = (range: NSRange, target: String)

    /// The `mailto:` query fields a mail program may be given. A draft is what the operator sees and
    /// sends himself; any other field (`attach`, `to`, `in-reply-to`, ...) is dropped.
    static let allowedMailFields: Set<String> = ["subject", "cc", "bcc", "body"]

    // MARK: - Disposition

    /// Classify a link target. `https`/`http` need a host; `mailto` needs one or more valid addresses,
    /// and is rebuilt with only the allowed query fields.
    static func disposition(for target: String) -> Disposition {
        let trimmed = target.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty, !trimmed.unicodeScalars.contains(where: isControlOrSpace),
              let colon = trimmed.firstIndex(of: ":") else { return .ignore }
        let scheme = trimmed[..<colon].lowercased()
        switch scheme {
        case "https", "http":
            guard let url = URL(string: trimmed),
                  let host = URLComponents(url: url, resolvingAgainstBaseURL: false)?.host, !host.isEmpty
            else { return .ignore }
            return .open(url)
        case "mailto":
            return mailtoURL(String(trimmed[trimmed.index(after: colon)...])).map(Disposition.open) ?? .ignore
        default:
            return .ignore
        }
    }

    /// `disposition(for:)` for a link attribute value (an `NSTextView` link is a `URL` or a `String`).
    static func disposition(forLink link: Any) -> Disposition {
        switch link {
        case let url as URL: return disposition(for: url.absoluteString)
        case let string as String: return disposition(for: string)
        default: return .ignore
        }
    }

    // MARK: - Detection

    /// The most characters a bare URL may have after its `scheme://`; a longer one is not linked at all
    /// (not linked truncated either): an address that long is not one a person typed or can check.
    static let maxURLLength = 2048

    /// The most links `detect(in:)` returns for one text, in order; the rest of the text stays plain.
    static let maxLinksPerText = 200

    /// The most URL candidates, and the most email candidates, examined in one text. A candidate that is
    /// rejected counts as much as one that is linked, so a text full of near-misses is bounded too.
    static let maxCandidatesPerText = 1000

    /// The longest whitespace-free run of text examined at all. A run longer than this holds no link: an
    /// address a person typed or can check is far shorter, and a wall of characters with no break in it
    /// is not read for links.
    static let maxRunLength = 8 * maxURLLength

    /// A text shorter than this is not remembered for the scan of a longer one: scanning it again is cheap.
    private static let minRememberedLength = 256

    /// How many scanned texts are remembered, so several replies streaming at once each extend their own.
    private static let rememberedScans = 8

    private static let urlRegex = try? NSRegularExpression(pattern: #"\bhttps?://[^\s<>"`]+"#, options: .caseInsensitive)
    private static let emailRegex = try? NSRegularExpression(
        pattern: #"(?<![\p{L}\p{N}._%+\-/:@])[A-Za-z0-9._%+\-]+@[\p{L}\p{N}\-]+(?:\.[\p{L}\p{N}\-]+)+"#)

    /// Detection results by text: the same text is read on every render and every scroll into view.
    private final class DetectionBox {
        let found: [Detected]
        init(_ found: [Detected]) { self.found = found }
    }
    private static let detectionCache: NSCache<NSString, DetectionBox> = {
        let cache = NSCache<NSString, DetectionBox>()
        cache.countLimit = 512
        cache.totalCostLimit = 8_000_000
        return cache
    }()

    /// What a scan leaves behind for the scan of a text that extends it.
    struct Scan {
        let text: String
        /// The text's length in UTF-16 units.
        let length: Int
        /// The links of the whole text, in order, at most `maxLinksPerText`.
        let links: [Detected]
        /// Where the last whitespace-free run starts (the text's length when it ends in whitespace). Nothing
        /// before it can change when more text is appended, so a longer text is scanned from here.
        let boundary: Int
        /// The locations of the URL candidates and of the email candidates examined (rejected ones too).
        let urlCandidates: [Int]
        let emailCandidates: [Int]
    }

    /// The work detection has done: scans run, and UTF-16 units examined by them.
    struct DetectionWork: Equatable {
        var scans = 0
        var units = 0
    }

    private static let state = NSLock()
    private static var remembered: [Scan] = []
    private static var work = DetectionWork()

    /// Bare `http(s)://` URLs and email addresses (linked as `mailto:`), in order, never overlapping.
    /// A trailing `.`, `,`, `;`, `:`, `!`, `?`, quote, or a closing bracket that has no opening one
    /// inside the URL, is punctuation around the URL and not part of it.
    ///
    /// Untrusted text, so the work is bounded: linear in the text (the result is cached per text, and a text
    /// that extends one scanned before is scanned from where that one's last whitespace-free run began, with
    /// the same result as a scan of the whole), no URL longer than `maxURLLength` after its scheme, at most
    /// `maxLinksPerText` links, at most `maxCandidatesPerText` URL candidates and as many email candidates
    /// examined, and no whitespace-free run longer than `maxRunLength` examined. A URL with a user name or
    /// password in it (`https://github.com@evil.example/`) is not linked: the part a reader takes for the
    /// host is not the host.
    static func detect(in text: String) -> [Detected] {
        let key = text as NSString
        if let cached = detectionCache.object(forKey: key) { return cached.found }
        let scanned = scan(text, resuming: scanExtended(by: key))
        remember(scanned)
        detectionCache.setObject(DetectionBox(scanned.links), forKey: key, cost: key.length)
        return scanned.links
    }

    /// `detect(in:)` with no memory of earlier texts: what a scan of the whole text finds. For tests.
    static func detectWholeText(_ text: String) -> [Detected] { scan(text, resuming: nil).links }

    /// What detection has done since `resetDetection()`. For tests.
    static var detectionWork: DetectionWork { state.withLock { work } }

    /// Forget every remembered text and result, and the work counted. For tests.
    static func resetDetection() {
        detectionCache.removeAllObjects()
        state.withLock { remembered = []; work = DetectionWork() }
    }

    /// The remembered scan of the longest text that `text` extends (or equals).
    private static func scanExtended(by text: NSString) -> Scan? {
        let candidates = state.withLock { remembered }
        return candidates.filter { $0.length <= text.length }.sorted { $0.length > $1.length }.first { extends(text, $0) }
    }

    /// Whether `text` starts with exactly the UTF-16 units of `scan`'s text (a comparison of memory, not a scan).
    private static func extends(_ text: NSString, _ scan: Scan) -> Bool {
        text.compare(scan.text, options: .literal, range: NSRange(location: 0, length: scan.length)) == .orderedSame
    }

    private static func remember(_ scanned: Scan) {
        guard scanned.length >= minRememberedLength else { return }
        let longer = scanned.text as NSString
        state.withLock {
            // A longer text replaces the shorter one it extends: one entry per reply being streamed.
            remembered.removeAll { scanned.length >= $0.length && extends(longer, $0) }
            remembered.append(scanned)
            if remembered.count > rememberedScans { remembered.removeFirst() }
        }
    }

    /// Whether a UTF-16 unit ends a whitespace-free run: ASCII tab, line feed, form feed, carriage return and
    /// space, and the Unicode separators (`\p{Z}`: no-break space, em space, line and paragraph separator,
    /// ideographic space, ...). Exactly what the regular expressions below take for white space (`\s`).
    private static func endsRun(_ unit: unichar) -> Bool {
        switch unit {
        case 0x09, 0x0A, 0x0C, 0x0D, 0x20, 0xA0, 0x1680, 0x2000...0x200A, 0x2028, 0x2029, 0x202F, 0x205F, 0x3000: return true
        default: return false
        }
    }

    /// Scan `text`, or only what follows `prior`'s boundary when `text` extends the text `prior` scanned.
    private static func scan(_ text: String, resuming prior: Scan?) -> Scan {
        let whole = text as NSString
        let length = whole.length
        var units = 0
        defer { state.withLock { work.scans += 1; work.units += units } }

        // Where this scan starts, and what it takes from the one before it.
        var start = 0
        var priorLinks: [Detected] = [], priorURLs: [Int] = [], priorEmails: [Int] = []
        if let prior {
            start = prior.boundary
            if prior.length - start > maxRunLength {
                // That scan's last run was already too long to be examined, and has only grown: pass its end.
                var end = prior.length
                while end < length, !endsRun(whole.character(at: end)) { end += 1 }
                units += end - prior.length
                if end == length {
                    return Scan(text: text, length: length, links: prior.links, boundary: prior.boundary,
                                urlCandidates: prior.urlCandidates, emailCandidates: prior.emailCandidates)
                }
                start = end
            }
            priorLinks = prior.links.filter { $0.range.location < start }
            priorURLs = prior.urlCandidates.filter { $0 < start }
            priorEmails = prior.emailCandidates.filter { $0 < start }
        }

        // One forward pass over the rest: the runs too long to examine, the runs holding a `://` (an address
        // after one is part of a URL), and where the last run starts. Every answer later is a lookup.
        let tailLength = length - start
        var units16 = [unichar](repeating: 0, count: tailLength)
        whole.getCharacters(&units16, range: NSRange(location: start, length: tailLength))
        units += tailLength
        var longRuns: [NSRange] = []
        var schemeRuns: [(start: Int, end: Int, scheme: Int)] = []
        var boundary = length
        var runStart = -1, scheme = -1
        var one: unichar = 0, two: unichar = 0
        func closeRun(at end: Int) {
            if end - runStart > maxRunLength {
                longRuns.append(NSRange(location: runStart, length: end - runStart))
            } else if scheme >= 0 {
                schemeRuns.append((runStart, end, scheme))
            }
        }
        for offset in 0..<tailLength {
            let unit = units16[offset]
            if endsRun(unit) {
                if runStart >= 0 { closeRun(at: start + offset); runStart = -1 }
                continue
            }
            if runStart < 0 { runStart = start + offset; scheme = -1; one = 0; two = 0 }
            if unit == 0x2F, one == 0x2F, two == 0x3A, scheme < 0 { scheme = start + offset - 2 }
            two = one
            one = unit
        }
        if runStart >= 0 { closeRun(at: length); boundary = runStart }

        // The text between the runs too long to examine: what the two expressions are run over.
        var segments: [NSRange] = []
        var cursor = start
        for run in longRuns {
            if run.location > cursor { segments.append(NSRange(location: cursor, length: run.location - cursor)) }
            cursor = NSMaxRange(run)
        }
        if cursor < length { segments.append(NSRange(location: cursor, length: length - cursor)) }

        let tail = start == 0 ? text : whole.substring(from: start)
        let tailText = tail as NSString
        let linkRoom = maxLinksPerText - priorLinks.count

        var urls: [Detected] = []
        var urlCandidates = priorURLs
        if linkRoom > 0, let urlRegex {
            for segment in segments where urls.count < linkRoom && urlCandidates.count < maxCandidatesPerText {
                let local = NSRange(location: segment.location - start, length: segment.length)
                units += segment.length
                urlRegex.enumerateMatches(in: tail, range: local) { match, _, stop in
                    guard let match else { return }
                    if urls.count >= linkRoom || urlCandidates.count >= maxCandidatesPerText { stop.pointee = true; return }
                    urlCandidates.append(start + match.range.location)
                    units += match.range.length
                    // The cap is on what follows "http://" or "https://", judged before any trimming.
                    let schemeLength = (tailText.character(at: match.range.location + 4) | 0x20) == 0x73 ? 8 : 7
                    guard match.range.length - schemeLength <= maxURLLength else { return }
                    let range = trimmedRange(match.range, in: tailText)
                    let candidate = tailText.substring(with: range)
                    guard userinfoHost(inTarget: candidate) == nil else { return }
                    if case .open = disposition(for: candidate) {
                        urls.append((NSRange(location: start + range.location, length: range.length), candidate))
                    }
                }
            }
        }

        var emails: [Detected] = []
        var emailCandidates = priorEmails
        var nextURL = 0, nextSchemeRun = 0
        if linkRoom > 0, let emailRegex {
            for segment in segments where emails.count < linkRoom && emailCandidates.count < maxCandidatesPerText {
                let local = NSRange(location: segment.location - start, length: segment.length)
                units += segment.length
                emailRegex.enumerateMatches(in: tail, range: local) { match, _, stop in
                    guard let match else { return }
                    if emails.count >= linkRoom || emailCandidates.count >= maxCandidatesPerText { stop.pointee = true; return }
                    let range = NSRange(location: start + match.range.location, length: match.range.length)
                    emailCandidates.append(range.location)
                    units += range.length
                    // Inside a link already found.
                    while nextURL < urls.count, NSMaxRange(urls[nextURL].range) <= range.location { nextURL += 1 }
                    if nextURL < urls.count, urls[nextURL].range.location < NSMaxRange(range) { return }
                    // After a `://` in the same run: part of an address, whatever it looks like.
                    while nextSchemeRun < schemeRuns.count, schemeRuns[nextSchemeRun].end <= range.location { nextSchemeRun += 1 }
                    if nextSchemeRun < schemeRuns.count, schemeRuns[nextSchemeRun].start <= range.location,
                       schemeRuns[nextSchemeRun].scheme + 3 <= range.location { return }
                    // No address has more than 254 characters, and each takes one or two UTF-16 units here.
                    guard range.length <= 2 * 254 else { return }
                    let address = tailText.substring(with: match.range)
                    guard isValidAddress(address) else { return }
                    emails.append((range, "mailto:" + address))
                }
            }
        }

        let found = (urls + emails).sorted { $0.range.location < $1.range.location }
        return Scan(text: text, length: length, links: Array((priorLinks + found).prefix(maxLinksPerText)),
                    boundary: boundary, urlCandidates: urlCandidates, emailCandidates: emailCandidates)
    }

    // MARK: - Deceptive text

    /// The longest link text read for what it claims; a longer one is not a label, and asks.
    static let maxClaimTextLength = 1024

    /// Visible text that names a different place than `target`: a URL, a bare host or an email address
    /// anywhere in it (`Sign in at github.com`) whose host (case-insensitive, IDN-normalised, trailing
    /// dot and one leading `www.` ignored; otherwise the WHOLE host, never a part of it) or address
    /// differs from the target's. Also true when the target itself hides its host behind a user name
    /// (`https://github.com@evil.example/`), or a `mailto:` target reaches anyone but the one address shown.
    static func mismatch(visibleText: String, target: String) -> Bool {
        let trimmedTarget = target.trimmingCharacters(in: .whitespaces)
        // A user name or password before the host: whatever the text says, the real host is called out.
        if userinfoHost(inTarget: trimmedTarget) != nil { return true }
        // Text that reorders itself (bidi override, embedding or isolate) can read as an address the
        // characters do not spell: the operator is asked.
        if visibleText.unicodeScalars.contains(where: { reorders($0) }) { return true }
        // A label this long is not a label.
        guard visibleText.utf16.count <= maxClaimTextLength else { return true }
        let text = readable(visibleText)
        // Every word of the text is a claim of its own, and so is any URL or address found whole in it.
        let separators = CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: ",;()[]{}<>\"|\u{2018}\u{2019}\u{201C}\u{201D}"))
        let tokens = text.components(separatedBy: separators).map { $0.trimmingCharacters(in: wrappingPunctuation) }
        // A word joined to the next by a colon (`see:github.com`) is two words; the whole word is still read as it was.
        let words = tokens + tokens.flatMap { colonParts(of: $0) }
        // Text that writes a URL with a name before the host (`https://github.com@evil.example/`) is dressed
        // as the name's site, whatever the target is.
        if words.contains(where: { userinfoHost(inTarget: $0) != nil }) { return true }
        let claims = words.compactMap { claim(in: $0) }
            + detect(in: text).compactMap { claim(in: $0.target) }
        guard !claims.isEmpty else { return false }
        // The target is read once, however many claims the text makes.
        let recipients = mailRecipients(inTarget: trimmedTarget)
        let targetHost = webHost(inTarget: trimmedTarget).map(comparableHost)
        return claims.contains { claim in
            switch claim {
            case .address(let said):
                guard let recipients else { return true }
                return recipients != [said]
            case .host(let said):
                guard let targetHost else { return true }
                return targetHost != comparableHost(said)
            }
        }
    }

    /// The parts of `token` on its colons that are not the colon of a scheme (`https://`): empty when it has
    /// none. Each part is trimmed like a word.
    private static func colonParts(of token: String) -> [String] {
        var parts: [String] = [], current = ""
        var index = token.startIndex
        while index < token.endIndex {
            let next = token.index(after: index)
            if token[index] == ":", next == token.endIndex || token[next] != "/" {
                parts.append(current)
                current = ""
            } else {
                current.append(token[index])
            }
            index = next
        }
        guard !parts.isEmpty else { return [] }
        parts.append(current)
        return parts.map { $0.trimmingCharacters(in: wrappingPunctuation) }
    }

    /// The text as a reader takes it: no zero-width or other format characters, compatibility forms
    /// folded (fullwidth letters and dots, the one-dot leader) and the ideographic full stops read as `.`.
    private static func readable(_ text: String) -> String {
        let visible = String(String.UnicodeScalarView(text.unicodeScalars.filter { $0.properties.generalCategory != .format }))
        return visible.precomposedStringWithCompatibilityMapping
            .replacingOccurrences(of: "\u{3002}", with: ".").replacingOccurrences(of: "\u{FF61}", with: ".")
    }

    /// For an `http(s)` target with a user name or password in it (`https://github.com@evil.example/`, or
    /// the backslash form `https://github.com\@evil.example/`): the real host, the part after the last
    /// `@`. nil for every other target.
    static func userinfoHost(inTarget target: String) -> String? {
        let trimmed = target.trimmingCharacters(in: .whitespaces)
        guard let colon = trimmed.firstIndex(of: ":"), ["http", "https"].contains(trimmed[..<colon].lowercased()) else { return nil }
        let rest = trimmed[trimmed.index(after: colon)...]
        guard rest.hasPrefix("//") else { return nil }
        let authority = rest.dropFirst(2).prefix { !"/?#".contains($0) }
        guard authority.contains("@") || authority.contains("\\") else { return nil }
        let afterAt = authority.split(separator: "@", omittingEmptySubsequences: false).last ?? ""
        var host = String(afterAt.prefix { $0 != "\\" })
        if let port = host.range(of: #":\d*$"#, options: .regularExpression) { host.removeSubrange(port) }
        return host.lowercased()
    }

    /// Whether an `http(s)` target's host is `localhost`, an IP address in any spelling (`127.0.0.1`,
    /// `2130706433`, `0x7f.1`, `[::1]`): the operator is asked before this opens.
    static func isLocalOrIPLiteral(target: String) -> Bool {
        guard case .open(let url) = disposition(for: target), url.scheme?.lowercased() != "mailto",
              let host = host(of: url) else { return false }
        let h = normalized(host)
        if h == "localhost" || h.hasSuffix(".localhost") || h.contains(":") || h.hasPrefix("[") { return true }
        // A host whose last label is a number is an IPv4 address (`0x7f.1`, `2130706433`).
        guard let last = h.split(separator: ".", omittingEmptySubsequences: false).last, !last.isEmpty else { return false }
        let digits = last.hasPrefix("0x") ? last.dropFirst(2) : last
        let isHex = last.hasPrefix("0x")
        return digits.isEmpty ? isHex : digits.allSatisfy { isHex ? $0.isHexDigit : $0.isASCII && $0.isNumber }
    }

    /// `text` as it may be shown to the operator: bidi controls, other format characters (zero-width,
    /// joiners, soft hyphen), control characters (including U+000B, U+000C and U+0085) and the line and
    /// paragraph separators (U+2028, U+2029) become U+FFFD, so none can reorder or hide the rest, and none
    /// can start a line of its own.
    static func displayText(_ text: String) -> String {
        String(String.UnicodeScalarView(text.unicodeScalars.map { scalar in
            switch scalar.properties.generalCategory {
            case .format, .control, .lineSeparator, .paragraphSeparator: return "\u{FFFD}"
            default: return scalar
            }
        }))
    }

    /// The most characters of the link's own text, or of the text read around it, the sheet shows.
    static let maxShownTextLength = 200

    /// `text` through `displayText`, cut with an ellipsis at `maxShownTextLength` characters. Only text the
    /// agent wrote is cut; the address and the host the sheet shows are never.
    static func shownText(_ text: String) -> String {
        let scalars = text.unicodeScalars
        let head = String(String.UnicodeScalarView(scalars.prefix(maxShownTextLength)))
        let cut = scalars.dropFirst(maxShownTextLength).first != nil
        return displayText(head) + (cut ? "\u{2026}" : "")
    }

    private static func reorders(_ scalar: Unicode.Scalar) -> Bool {
        (0x202A...0x202E).contains(scalar.value) || (0x2066...0x2069).contains(scalar.value) || scalar.value == 0x61C
    }

    private static let wrappingPunctuation = CharacterSet(charactersIn: ".,;:!?()[]{}<>'\"\u{2018}\u{2019}\u{201C}\u{201D}")

    /// The host as shown to the operator: Unicode, unless a label mixes scripts (Latin with Cyrillic or
    /// Greek, say), in which case the `xn--` (punycode) form, which cannot pass for the look-alike.
    static func displayHost(_ host: String) -> String {
        let lowered = unicodeHost(host)
        let mixes = lowered.split(separator: ".").contains { scripts(in: String($0)).count > 1 }
        return mixes ? asciiHost(lowered) : lowered
    }

    /// The host spelled out in full for the operator: the host, and for a non-ASCII one its `xn--` form
    /// beside it. nil for a `mailto:` target (the address is the target) and anything that does not open.
    static func hostNote(forTarget target: String) -> String? {
        guard case .open(let url) = disposition(for: target), url.scheme?.lowercased() != "mailto",
              let host = host(of: url) else { return nil }
        let unicode = unicodeHost(host)
        let ascii = asciiHost(unicode)
        return unicode == ascii ? ascii : "\(unicode) (\(ascii))"
    }

    /// The host in Unicode: any `xn--` label (the URL type can punycode a host) decoded, lowercased.
    private static func unicodeHost(_ host: String) -> String {
        normalized(host).split(separator: ".", omittingEmptySubsequences: false).map { label -> String in
            let s = String(label)
            guard s.hasPrefix("xn--"), let decoded = Punycode.decode(String(s.dropFirst(4))) else { return s }
            return decoded
        }.joined(separator: ".")
    }

    /// What the hover shows for `url`: its address with the host through `displayHost`, and where the
    /// host (for `mailto:`, the first address's domain) sits in that text, to be emphasised.
    static func displayTarget(_ url: URL) -> (text: String, hostRange: NSRange?) {
        let whole = url.absoluteString
        if url.scheme?.lowercased() == "mailto" {
            let shown = displayText(whole)
            let ns = shown as NSString
            let at = ns.range(of: "@")
            guard at.location != NSNotFound else { return (shown, nil) }
            var end = ns.length
            for stop in ["?", ","] {
                let r = ns.range(of: stop, range: NSRange(location: at.location, length: ns.length - at.location))
                if r.location != NSNotFound { end = min(end, r.location) }
            }
            let start = at.location + 1
            return (shown, NSRange(location: start, length: end - start))
        }
        guard let components = URLComponents(string: whole), let hostRange = components.rangeOfHost,
              let host = components.host else { return (displayText(whole), nil) }
        // The scheme and the host are shown in full, always. A non-ASCII host has its `xn--` form beside
        // it. Only the path, query and fragment give way, so a long address never loses its end of host.
        let shown = displayText(displayHost(host))
        let ascii = asciiHost(unicodeHost(host))
        let note = shown == ascii ? "" : " (\(ascii))"
        let prefix = displayText(String(whole[..<hostRange.lowerBound]))
        var tail = displayText(String(whole[hostRange.upperBound...]))
        if tail.count > maxHoverTail { tail = String(tail.prefix(maxHoverTail)) + "\u{2026}" }
        return (prefix + shown + note + tail, NSRange(location: (prefix as NSString).length, length: (shown as NSString).length))
    }

    /// The most of a web address after its host (port, path, query, fragment) the hover shows.
    static let maxHoverTail = 80

    /// The host of an openable web URL, or nil.
    static func host(of url: URL) -> String? {
        URLComponents(url: url, resolvingAgainstBaseURL: false)?.host.flatMap { $0.isEmpty ? nil : $0 }
    }

    // MARK: - Claims in visible text

    private enum Claim {
        case address(String)
        case host(String)
    }

    private static let emailOnly = try? NSRegularExpression(
        pattern: #"^[A-Za-z0-9._%+\-']+@[\p{L}\p{N}\-]+(?:\.[\p{L}\p{N}\-]+)+$"#)
    private static let bareHost = try? NSRegularExpression(
        pattern: #"^((?:[\p{L}\p{N}\-]+\.)+[\p{L}\p{N}\-]+)(?::\d+)?(?:[/?#].*)?$"#)

    /// Endings that make `name.ext` a file name rather than a web address (`README.md`, `main.rs`).
    /// Any other alphabetic ending is taken as a top-level domain. Endings that are real top-level
    /// domains people run sites on (`app`, `zip`, `mov`, `so`) are deliberately not here.
    private static let fileExtensions: Set<String> = [
        "md", "rs", "py", "js", "ts", "tsx", "jsx", "txt", "json", "yml", "yaml", "swift", "go", "rb", "php",
        "css", "sh", "toml", "lock", "log", "png", "jpg", "jpeg", "gif", "svg", "pdf", "csv", "xml", "java",
        "kt", "c", "h", "cpp", "hpp", "m", "mm", "cs", "sql", "ini", "cfg", "conf", "env", "bak", "tmp",
        "gz", "tar", "dmg", "exe", "dll", "a", "o", "pl", "lua", "vue", "mjs", "cjs",
        "rst", "tex", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "html", "htm", "wav", "mp3", "mp4",
    ]

    private static func claim(in text: String) -> Claim? {
        guard !text.isEmpty, !text.contains(where: { $0.isWhitespace }) else { return nil }
        let lowered = text.lowercased()
        if lowered.hasPrefix("mailto:") {
            let address = String(text.dropFirst("mailto:".count))
            return isValidAddress(address) ? .address(address.lowercased()) : nil
        }
        if isValidAddress(text) { return .address(lowered) }
        if lowered.hasPrefix("https://") || lowered.hasPrefix("http://") {
            guard let url = URL(string: text), let host = host(of: url) else { return nil }
            return .host(host)
        }
        // A scheme-less claim: `github.com`, `www.github.com/x`.
        let ns = text as NSString
        guard let match = bareHost?.firstMatch(in: text, range: NSRange(location: 0, length: ns.length)) else { return nil }
        let host = ns.substring(with: match.range(at: 1))
        let tld = host.split(separator: ".").last.map { String($0).lowercased() } ?? ""
        let hasPath = text.contains("/")
        let looksLikeTLD = tld.count >= 2 && tld.unicodeScalars.allSatisfy { CharacterSet.letters.contains($0) }
            && !fileExtensions.contains(tld)
        guard lowered.hasPrefix("www.") || hasPath || looksLikeTLD else { return nil }
        return .host(host)
    }

    private static func webHost(inTarget target: String) -> String? {
        guard case .open(let url) = disposition(for: target), url.scheme != "mailto" else { return nil }
        return host(of: url)
    }

    /// Everyone a `mailto:` target would write to: the address list plus any `cc` and `bcc`, lowercased.
    private static func mailRecipients(inTarget target: String) -> Set<String>? {
        guard case .open(let url) = disposition(for: target), url.scheme?.lowercased() == "mailto" else { return nil }
        let rest = String(url.absoluteString.dropFirst("mailto:".count))
        let parts = rest.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false)
        func list(_ raw: String) -> [String] {
            (raw.removingPercentEncoding ?? raw).split(separator: ",").map { $0.lowercased() }
        }
        var recipients = Set(list(parts.first.map(String.init) ?? ""))
        if parts.count == 2 {
            for field in parts[1].split(separator: "&") {
                let pair = field.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
                guard pair.count == 2, ["cc", "bcc"].contains(pair[0].lowercased()) else { continue }
                recipients.formUnion(list(String(pair[1])))
            }
        }
        return recipients
    }

    // MARK: - mailto

    /// `mailto:` with the allowed fields only, or nil when there is no valid address.
    private static func mailtoURL(_ rest: String) -> URL? {
        let parts = rest.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false)
        guard let list = parts.first.map(String.init) else { return nil }
        let decodedList = list.removingPercentEncoding ?? list
        let addresses = decodedList.split(separator: ",", omittingEmptySubsequences: false).map(String.init)
        guard !addresses.isEmpty, addresses.allSatisfy(isValidAddress) else { return nil }

        var result = "mailto:" + addresses.map { encode($0, keeping: "@+") }.joined(separator: ",")
        if parts.count == 2 {
            var kept: [String] = []
            for field in parts[1].split(separator: "&") {
                let pair = field.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
                let name = (pair[0].removingPercentEncoding ?? String(pair[0])).lowercased()
                guard allowedMailFields.contains(name) else { continue }
                let raw = pair.count == 2 ? String(pair[1]) : ""
                let value = raw.removingPercentEncoding ?? raw
                // A cc/bcc field is a list of recipients, so it must be addresses.
                if name == "cc" || name == "bcc" {
                    let list = value.split(separator: ",", omittingEmptySubsequences: false).map(String.init)
                    guard !list.isEmpty, list.allSatisfy(isValidAddress) else { continue }
                    kept.append("\(name)=" + list.map { encode($0, keeping: "@+") }.joined(separator: ","))
                } else {
                    kept.append("\(name)=" + encode(value, keeping: ""))
                }
            }
            if !kept.isEmpty { result += "?" + kept.joined(separator: "&") }
        }
        return URL(string: result)
    }

    private static func encode(_ string: String, keeping extra: String) -> String {
        var allowed = CharacterSet.alphanumerics
        allowed.insert(charactersIn: "-._~" + extra)
        return string.addingPercentEncoding(withAllowedCharacters: allowed) ?? ""
    }

    private static let addressRegex = try? NSRegularExpression(
        pattern: #"^[A-Za-z0-9._%+\-']+@[\p{L}\p{N}\-]+(?:\.[\p{L}\p{N}\-]+)+$"#)

    private static func isValidAddress(_ string: String) -> Bool {
        guard string.count <= 254 else { return false }
        return addressRegex?.firstMatch(in: string, range: NSRange(location: 0, length: (string as NSString).length)) != nil
    }

    // MARK: - Detection helpers

    private static func isControlOrSpace(_ scalar: Unicode.Scalar) -> Bool {
        scalar.value < 0x21 || scalar.value == 0x7F || CharacterSet.whitespacesAndNewlines.contains(scalar)
            || CharacterSet.controlCharacters.contains(scalar) || scalar.properties.generalCategory == .format
            || (0x200B...0x200F).contains(scalar.value) || scalar.value == 0x61C
            || (0x202A...0x202E).contains(scalar.value) || (0x2066...0x2069).contains(scalar.value)
    }

    /// `range` without the sentence punctuation that trails a URL. One pass: the brackets are counted
    /// once, then the end walks back, so the time is linear however many closers trail the URL.
    private static func trimmedRange(_ range: NSRange, in text: NSString) -> NSRange {
        var opens: [unichar: Int] = [0x28: 0, 0x5B: 0, 0x7B: 0]    // ( [ {
        var closes: [unichar: Int] = [0x29: 0, 0x5D: 0, 0x7D: 0]   // ) ] }
        for index in range.location..<NSMaxRange(range) {
            let unit = text.character(at: index)
            if opens[unit] != nil { opens[unit, default: 0] += 1 } else if closes[unit] != nil { closes[unit, default: 0] += 1 }
        }
        let openerFor: [unichar: unichar] = [0x29: 0x28, 0x5D: 0x5B, 0x7D: 0x7B]
        let punctuation = Set(".,;:!?'\"*_".utf16)
        var end = NSMaxRange(range)
        while end > range.location {
            let last = text.character(at: end - 1)
            if punctuation.contains(last) {
                end -= 1
            } else if let opener = openerFor[last], closes[last, default: 0] > opens[opener, default: 0] {
                closes[last, default: 0] -= 1
                end -= 1
            } else {
                break
            }
        }
        return NSRange(location: range.location, length: end - range.location)
    }

    // MARK: - Hosts and punycode

    private static func normalized(_ host: String) -> String {
        var h = host.precomposedStringWithCompatibilityMapping.lowercased()
        while h.hasSuffix(".") { h.removeLast() }
        return h
    }

    /// The comparison form of a host: normalised, ASCII, no leading `www.`.
    private static func comparableHost(_ host: String) -> String {
        let ascii = asciiHost(normalized(host))
        return ascii.hasPrefix("www.") ? String(ascii.dropFirst(4)) : ascii
    }

    /// Every non-ASCII label as `xn--` punycode.
    private static func asciiHost(_ host: String) -> String {
        host.split(separator: ".", omittingEmptySubsequences: false).map { label -> String in
            let s = String(label)
            guard !s.unicodeScalars.allSatisfy({ $0.isASCII }) else { return s }
            return Punycode.encode(s).map { "xn--" + $0 } ?? s
        }.joined(separator: ".")
    }

    private enum Script: Hashable { case latin, greek, cyrillic, armenian, hebrew, arabic, cjk, thai, devanagari, other }

    /// The scripts of the letters in `label` (digits and hyphens belong to every script).
    private static func scripts(in label: String) -> Set<Script> {
        var set = Set<Script>()
        for scalar in label.unicodeScalars where CharacterSet.letters.contains(scalar) {
            switch scalar.value {
            case 0x41...0x5A, 0x61...0x7A, 0xC0...0x24F, 0x1E00...0x1EFF: set.insert(.latin)
            case 0x370...0x3FF, 0x1F00...0x1FFF: set.insert(.greek)
            case 0x400...0x52F, 0x1C80...0x1C8F, 0x2DE0...0x2DFF, 0xA640...0xA69F: set.insert(.cyrillic)
            case 0x530...0x58F: set.insert(.armenian)
            case 0x590...0x5FF: set.insert(.hebrew)
            case 0x600...0x6FF, 0x750...0x77F: set.insert(.arabic)
            case 0x3040...0x30FF, 0x3400...0x4DBF, 0x4E00...0x9FFF, 0x1100...0x11FF, 0xAC00...0xD7AF: set.insert(.cjk)
            case 0xE00...0xE7F: set.insert(.thai)
            case 0x900...0x97F: set.insert(.devanagari)
            default: set.insert(.other)
            }
        }
        return set
    }
}

/// RFC 3492 punycode, encoding only (what `xn--` labels need).
enum Punycode {
    private static let base = 36, tMin = 1, tMax = 26, skew = 38, damp = 700, initialBias = 72, initialN = 128

    static func encode(_ input: String) -> String? {
        let scalars = input.unicodeScalars.map { Int($0.value) }
        var output = scalars.filter { $0 < 128 }.map { Character(Unicode.Scalar(UInt8($0))) }
        let basicCount = output.count
        var handled = basicCount
        if basicCount > 0 { output.append("-") }
        var n = initialN, delta = 0, bias = initialBias

        while handled < scalars.count {
            guard let m = scalars.filter({ $0 >= n }).min() else { return nil }
            let (grown, overflow) = (m - n).multipliedReportingOverflow(by: handled + 1)
            guard !overflow else { return nil }
            delta += grown
            n = m
            for c in scalars {
                if c < n { delta += 1 }
                if c == n {
                    var q = delta
                    var k = base
                    while true {
                        let t = k <= bias ? tMin : (k >= bias + tMax ? tMax : k - bias)
                        if q < t { break }
                        output.append(digit(t + (q - t) % (base - t)))
                        q = (q - t) / (base - t)
                        k += base
                    }
                    output.append(digit(q))
                    bias = adapt(delta: delta, points: handled + 1, first: handled == basicCount)
                    delta = 0
                    handled += 1
                }
            }
            delta += 1
            n += 1
        }
        return String(output)
    }

    /// Decodes the part of an `xn--` label after the prefix, or nil when it is not valid punycode.
    static func decode(_ input: String) -> String? {
        let chars = Array(input.unicodeScalars)
        var output: [Int] = []
        var index = 0
        if let dash = chars.lastIndex(of: "-") {
            output = chars[..<dash].map { Int($0.value) }
            index = dash + 1
        }
        var n = initialN, i = 0, bias = initialBias
        while index < chars.count {
            let oldI = i
            var w = 1
            var k = base
            while true {
                guard index < chars.count, let d = digitValue(chars[index]) else { return nil }
                index += 1
                let (gain, overflow) = d.multipliedReportingOverflow(by: w)
                guard !overflow else { return nil }
                i += gain
                let t = k <= bias ? tMin : (k >= bias + tMax ? tMax : k - bias)
                if d < t { break }
                let (next, wOverflow) = w.multipliedReportingOverflow(by: base - t)
                guard !wOverflow else { return nil }
                w = next
                k += base
            }
            bias = adapt(delta: i - oldI, points: output.count + 1, first: oldI == 0)
            n += i / (output.count + 1)
            i %= output.count + 1
            output.insert(n, at: i)
            i += 1
        }
        var scalars = String.UnicodeScalarView()
        for value in output {
            guard let scalar = Unicode.Scalar(UInt32(value)) else { return nil }
            scalars.append(scalar)
        }
        return String(scalars)
    }

    private static func digitValue(_ s: Unicode.Scalar) -> Int? {
        switch s.value {
        case 0x61...0x7A: return Int(s.value) - 0x61
        case 0x41...0x5A: return Int(s.value) - 0x41
        case 0x30...0x39: return Int(s.value) - 0x30 + 26
        default: return nil
        }
    }

    private static func digit(_ d: Int) -> Character {
        Character(Unicode.Scalar(UInt8(d < 26 ? d + 97 : d - 26 + 48)))
    }

    private static func adapt(delta: Int, points: Int, first: Bool) -> Int {
        var d = first ? delta / damp : delta / 2
        d += d / points
        var k = 0
        while d > ((base - tMin) * tMax) / 2 {
            d /= base - tMin
            k += base
        }
        return k + (base - tMin + 1) * d / (d + skew)
    }
}
