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

    private static let urlRegex = try? NSRegularExpression(pattern: #"\bhttps?://[^\s<>"`]+"#, options: .caseInsensitive)
    private static let emailRegex = try? NSRegularExpression(
        pattern: #"(?<![\p{L}\p{N}._%+\-/:@])[A-Za-z0-9._%+\-]+@[\p{L}\p{N}\-]+(?:\.[\p{L}\p{N}\-]+)+"#)

    /// Bare `http(s)://` URLs and email addresses (linked as `mailto:`), in order, never overlapping.
    /// A trailing `.`, `,`, `;`, `:`, `!`, `?`, quote, or a closing bracket that has no opening one
    /// inside the URL, is punctuation around the URL and not part of it.
    static func detect(in text: String) -> [Detected] {
        let ns = text as NSString
        let full = NSRange(location: 0, length: ns.length)
        var found: [Detected] = []

        urlRegex?.enumerateMatches(in: text, range: full) { match, _, _ in
            guard let match else { return }
            let range = trimmedRange(match.range, in: ns)
            let candidate = ns.substring(with: range)
            if case .open = disposition(for: candidate) { found.append((range, candidate)) }
        }
        emailRegex?.enumerateMatches(in: text, range: full) { match, _, _ in
            guard let match else { return }
            let range = match.range
            if found.contains(where: { NSIntersectionRange($0.range, range).length > 0 }) { return }
            if tokenBefore(range.location, in: ns).contains("://") { return }
            let address = ns.substring(with: range)
            guard isValidAddress(address) else { return }
            found.append((range, "mailto:" + address))
        }
        return found.sorted { $0.range.location < $1.range.location }
    }

    // MARK: - Deceptive text

    /// Visible text that parses as a URL, a bare host or an email address and names a different host
    /// (case-insensitive, IDN-normalised, a leading `www.` ignored) or address than `target`.
    static func mismatch(visibleText: String, target: String) -> Bool {
        // Text that reorders itself (bidi override, embedding or isolate) can read as an address the
        // characters do not spell: the operator is asked.
        if visibleText.unicodeScalars.contains(where: { reorders($0) }) { return true }
        // What the reader sees: no zero-width characters, no wrapping punctuation.
        let visible = String(String.UnicodeScalarView(visibleText.unicodeScalars.filter { $0.properties.generalCategory != .format }))
        let text = visible.trimmingCharacters(in: CharacterSet.whitespacesAndNewlines.union(wrappingPunctuation))
        // The whole text as one claim, else any URL or address inside it (`[https://a.com/x ›](...)`).
        let claims = claim(in: text).map { [$0] } ?? detect(in: text).compactMap { claim(in: $0.target) }
        let trimmedTarget = target.trimmingCharacters(in: .whitespaces)
        return claims.contains { claim in
            switch claim {
            case .address(let said):
                guard let addresses = mailAddresses(inTarget: trimmedTarget) else { return true }
                return !addresses.contains(said)
            case .host(let said):
                guard let host = webHost(inTarget: trimmedTarget) else { return true }
                return comparableHost(host) != comparableHost(said)
            }
        }
    }

    private static func reorders(_ scalar: Unicode.Scalar) -> Bool {
        (0x202A...0x202E).contains(scalar.value) || (0x2066...0x2069).contains(scalar.value) || scalar.value == 0x61C
    }

    private static let wrappingPunctuation = CharacterSet(charactersIn: ".,;:!?()[]{}<>'\"\u{2018}\u{2019}\u{201C}\u{201D}")

    /// The host as shown to the operator: Unicode, unless a label mixes scripts (Latin with Cyrillic or
    /// Greek, say), in which case the `xn--` (punycode) form, which cannot pass for the look-alike.
    static func displayHost(_ host: String) -> String {
        // A host may arrive already in `xn--` form (the URL type can punycode it): look at what it says.
        let lowered = normalized(host).split(separator: ".", omittingEmptySubsequences: false).map { label -> String in
            let s = String(label)
            guard s.hasPrefix("xn--"), let decoded = Punycode.decode(String(s.dropFirst(4))) else { return s }
            return decoded
        }.joined(separator: ".")
        let mixes = lowered.split(separator: ".").contains { scripts(in: String($0)).count > 1 }
        return mixes ? asciiHost(lowered) : lowered
    }

    /// What the hover shows for `url`: its address with the host through `displayHost`, and where the
    /// host (for `mailto:`, the first address's domain) sits in that text, to be emphasised.
    static func displayTarget(_ url: URL) -> (text: String, hostRange: NSRange?) {
        let whole = url.absoluteString
        if url.scheme?.lowercased() == "mailto" {
            let ns = whole as NSString
            let at = ns.range(of: "@")
            guard at.location != NSNotFound else { return (whole, nil) }
            var end = ns.length
            for stop in ["?", ","] {
                let r = ns.range(of: stop, range: NSRange(location: at.location, length: ns.length - at.location))
                if r.location != NSNotFound { end = min(end, r.location) }
            }
            let start = at.location + 1
            return (whole, NSRange(location: start, length: end - start))
        }
        guard let components = URLComponents(string: whole), let hostRange = components.rangeOfHost,
              let host = components.host else { return (whole, nil) }
        let shown = displayHost(host)
        let prefix = String(whole[..<hostRange.lowerBound])
        let text = prefix + shown + String(whole[hostRange.upperBound...])
        return (text, NSRange(location: (prefix as NSString).length, length: (shown as NSString).length))
    }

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

    private static func mailAddresses(inTarget target: String) -> Set<String>? {
        guard case .open(let url) = disposition(for: target), url.scheme?.lowercased() == "mailto" else { return nil }
        let rest = String(url.absoluteString.dropFirst("mailto:".count))
        let list = rest.split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
        let decoded = list.removingPercentEncoding ?? list
        return Set(decoded.split(separator: ",").map { $0.lowercased() })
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
            || CharacterSet.controlCharacters.contains(scalar) || (0x200B...0x200F).contains(scalar.value)
            || (0x202A...0x202E).contains(scalar.value) || (0x2066...0x2069).contains(scalar.value)
    }

    /// The text from the last whitespace before `index` up to `index`.
    private static func tokenBefore(_ index: Int, in text: NSString) -> String {
        var start = index
        while start > 0, !CharacterSet.whitespacesAndNewlines.contains(Unicode.Scalar(text.character(at: start - 1)) ?? " ") {
            start -= 1
        }
        return text.substring(with: NSRange(location: start, length: index - start))
    }

    /// `range` without the sentence punctuation that trails a URL.
    private static func trimmedRange(_ range: NSRange, in text: NSString) -> NSRange {
        var end = range.location + range.length
        let pairs: [Character: Character] = [")": "(", "]": "[", "}": "{"]
        while end > range.location {
            let piece = text.substring(with: NSRange(location: range.location, length: end - range.location))
            guard let last = piece.last else { break }
            if ".,;:!?'\"*_".contains(last) {
                end -= (String(last) as NSString).length
            } else if let opener = pairs[last] {
                let opens = piece.filter { $0 == opener }.count
                let closes = piece.filter { $0 == last }.count
                if closes > opens { end -= 1 } else { break }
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
