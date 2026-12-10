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
//   * the hosts are those the screens visible at capture reported (`PreparedImage.shownHosts`),
//     minus the destination itself, as the app names them, sorted;
//   * none left (every screen was the destination's, or the screen reported no host content:
//     Settings, a Queue with no host rows) means NO line;
//   * otherwise one plain line: `This picture shows content from <a>.`, `… from <a> and <b>.`,
//     `… from <a>, <b> and <c>.`
// A host name goes through the approval card's own sanitiser (`ApprovalDisplayModel.contextText`):
// a line break or bidi control in it shows as its visible token, so the line stays one line, read
// left to right as written.

import Foundation

public enum SourceHostLine {

    /// The line for a picture that showed `shownHosts`, sent to a session on `destination`; nil when
    /// no host other than the destination was shown.
    public static func sourceLine(shownHosts: Set<String>, destination: String) -> String? {
        let others = Set(shownHosts.filter { $0 != destination }.map { name in
            ApprovalDisplayModel.contextText(name, keepingLineFeeds: false)
        }.filter { !$0.isEmpty }).sorted()
        guard let last = others.last else { return nil }
        let names = others.count == 1 ? last : others.dropLast().joined(separator: ", ") + " and " + last
        return "This picture shows content from \(names)."
    }

    /// The line for the pictures about to go: the hosts of every picture captured from the app's own
    /// screen, together; photos and pasted pictures add none.
    public static func sourceLine(pictures: [PreparedImage], destination: String) -> String? {
        let shown = pictures.filter { $0.source == .appScreen }.reduce(into: Set<String>()) {
            $0.formUnion($1.shownHosts)
        }
        return sourceLine(shownHosts: shown, destination: destination)
    }

    /// What the tray says under the pictures, so he sees exactly what goes.
    public static func trayText(_ line: String) -> String { "Will add: \(line)" }
}
