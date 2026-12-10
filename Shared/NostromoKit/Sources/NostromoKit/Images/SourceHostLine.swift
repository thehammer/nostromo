// NostromoKit — SourceHostLine.swift
//
// "Send this screen": when the picture shows another Mac's content, the message says so. A
// screenshot taken in the phone app can show a session on one personal Mac and be sent into a
// session on another; the receiving agent cannot tell the content is not its own session's.
//
// The rule (pure; the line is ordinary message text, so what is previewed in the tray is what is
// signed and sent):
//   * only a picture captured by "This screen" (`ImageSource.appScreen`) can carry it: a photo or a
//     pasted picture never does, whatever it was given;
//   * the hosts are those the screens visible at capture reported (`PreparedImage.shownHosts`), BY
//     IDENTITY (the primary as the primary, a satellite by its host name), minus the destination
//     itself. The app's display label for the primary ("This Mac") is never used: to an agent on
//     another host it reads as that host's own Mac, the opposite of the point;
//   * the primary is named by its real host name when the phone knows one that passes
//     `HostName.isValid` (and that is not also the destination's or another shown host's name, which
//     would read as the same host), else by the fixed phrase `the primary host`, last;
//   * every satellite name must pass `HostName.isValid` (the rule `DaemonStore` already applies); one
//     that fails is left out, and when that leaves no name for a capture that did show another host
//     the line says `another host`;
//   * none left (every screen was the destination's, or the screen reported no host content:
//     Settings, a Queue with no host rows) means NO line;
//   * otherwise one plain line: `The screenshot shows content from <a>.` for one screen picture,
//     `The screenshots show content from <a> and <b>.` for two or more (so a Photos picture beside
//     it is not taken to be the subject); names sorted, `a, b and c`.

import Foundation

public enum SourceHostLine {

    /// How the line names the primary when no usable real name is known.
    public static let primaryPhrase = "the primary host"
    /// What the line says when a host was shown but no valid name can be given for it.
    public static let unnamedPhrase = "another host"

    /// The line for `screenshots` screen pictures that showed `shownHosts`, sent to a session on the
    /// satellite `destination`; nil when no host other than the destination was shown.
    /// `primaryName` is the primary's real host name when the phone knows it.
    public static func sourceLine(shownHosts: Set<ShownHost>, destination: String, primaryName: String? = nil,
                                  screenshots: Int = 1) -> String? {
        let others = shownHosts.filter { $0 != .satellite(destination) }
        guard !others.isEmpty else { return nil }
        var names = Set<String>()
        for case .satellite(let name) in others where HostName.isValid(name) { names.insert(name) }
        var sorted = names
        var phraseLast: String?
        if others.contains(.primary) {
            if let primaryName, HostName.isValid(primaryName), primaryName != destination,
               !names.contains(primaryName) {
                sorted.insert(primaryName)
            } else {
                phraseLast = primaryPhrase
            }
        }
        var list = sorted.sorted()
        if let phraseLast { list.append(phraseLast) }
        if list.isEmpty { list = [unnamedPhrase] }
        let joined = list.count == 1 ? list[0] : list.dropLast().joined(separator: ", ") + " and " + list[list.count - 1]
        return screenshots == 1 ? "The screenshot shows content from \(joined)."
                                : "The screenshots show content from \(joined)."
    }

    /// The line for the pictures about to go: the hosts of every picture captured from the app's own
    /// screen, together; photos and pasted pictures add none.
    public static func sourceLine(pictures: [PreparedImage], destination: String, primaryName: String? = nil) -> String? {
        let screens = pictures.filter { $0.source == .appScreen }
        let shown = screens.reduce(into: Set<ShownHost>()) { $0.formUnion($1.shownHosts) }
        return sourceLine(shownHosts: shown, destination: destination, primaryName: primaryName,
                          screenshots: screens.count)
    }

    /// What the tray says under the pictures, so he sees exactly what goes.
    public static func trayText(_ line: String) -> String { "Will add: \(line)" }
}
